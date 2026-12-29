//! Penilaian tiap proses dan path: seberapa aman dihentikan atau dihapus, apa
//! sebabnya, apa akibatnya, dan siapa yang memakainya. Yang tidak diketahui
//! selalu [`Safety::HatiHati`], tidak pernah [`Safety::Aman`].

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::artifacts::{AgentSession, Artifact, ArtifactKind, is_clearly_abandoned};
use crate::identify::FileKind;
use crate::privacy::is_app_data;
use crate::procs::{ProcInfo, is_dev, is_shell, names, refusal};
use crate::safety::{inside, normalize, resolve};
use crate::util::TRASH;

/// File yang diubah lebih baru dari ini mungkin masih dipakai.
const RECENT: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const RECENT_REASON: &str = "diubah kurang dari 30 hari lalu";
const CONTAINER_REASON: &str =
    "folder Containers: bisa berisi dokumen dan data yang dibuat di aplikasi itu";

const NO_KEPT_COPY: &str =
    "tidak ada salinan yang disisakan di luar cache, folder sementara, atau data aplikasi";

/// Urut dari yang paling aman.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Safety {
    Aman,
    #[default]
    HatiHati,
    /// Tidak pernah bisa dipilih.
    Bahaya,
}

impl Safety {
    /// Ikon dan tulisan, supaya terbaca tanpa melihat warnanya.
    pub fn badge(self) -> &'static str {
        match self {
            Self::Aman => "✔ Aman",
            Self::HatiHati => "⚠ Hati-hati",
            Self::Bahaya => "✖ Bahaya",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdict {
    pub level: Safety,
    pub reasons: Vec<String>,
    /// Akibat bila dihapus atau dihentikan, satu kalimat pendek.
    pub effect: String,
}

/// Pemakai yang terlihat: PID dan nama proses.
pub type Users = [(u32, String)];

impl Verdict {
    /// Hati-hati bila ada yang perlu diwaspadai; bila tidak, aman karena `safe`.
    fn from_doubts(doubts: Vec<String>, safe: &str, effect: impl Into<String>) -> Self {
        let (level, reasons) = if doubts.is_empty() {
            (Safety::Aman, vec![safe.to_string()])
        } else {
            (Safety::HatiHati, doubts)
        };
        Verdict {
            level,
            reasons,
            effect: effect.into(),
        }
    }

    fn danger(reason: &str, effect: &str) -> Self {
        Verdict {
            level: Safety::Bahaya,
            reasons: vec![reason.to_string()],
            effect: effect.to_string(),
        }
    }

    pub fn is_safe(&self) -> bool {
        self.level == Safety::Aman
    }

    pub fn is_blocked(&self) -> bool {
        self.level == Safety::Bahaya
    }

    pub fn reason_text(&self) -> String {
        self.reasons.join("; ")
    }

    /// Penilaian yang sama setelah semua salinan yang layak disimpan dipilih.
    pub fn without_kept_copy(&self) -> Self {
        let mut verdict = self.clone();
        if verdict.is_safe() {
            verdict.level = Safety::HatiHati;
            verdict.reasons = vec![NO_KEPT_COPY.to_string()];
        }
        verdict
    }
}

/// Bisa tidaknya yang dihapus dikembalikan.
pub fn removal_effect(permanent: bool) -> String {
    if permanent {
        "Dihapus permanen, tidak bisa dikembalikan.".into()
    } else {
        format!("Masuk {TRASH}, bisa dikembalikan.")
    }
}

fn user_list(users: &Users) -> String {
    const SHOWN: usize = 3;
    let shown: Vec<String> = users
        .iter()
        .take(SHOWN)
        .map(|(pid, name)| format!("{name} ({pid})"))
        .collect();
    let rest = users.len().saturating_sub(SHOWN);
    let more = if rest > 0 {
        format!(" +{rest}")
    } else {
        String::new()
    };
    shown.join(", ") + &more
}

fn used_reason(users: &Users) -> String {
    format!("sedang dipakai {}", user_list(users))
}

/// Isi "Dipakai oleh". `None` berarti belum diperiksa. Tanpa pemakai yang
/// terlihat tidak ditulis "tidak dipakai", karena belum tentu benar.
pub fn users_text(users: Option<&Users>) -> String {
    match users {
        None => "belum diperiksa".into(),
        Some([]) => "tidak terdeteksi".into(),
        Some(users) => user_list(users),
    }
}

/// Waktu yang tidak diketahui atau di masa depan dianggap baru.
fn is_recent(modified: Option<SystemTime>, now: SystemTime) -> bool {
    modified
        .and_then(|time| now.duration_since(time).ok())
        .is_none_or(|age| age < RECENT)
}

fn recent_reason(modified: Option<SystemTime>) -> &'static str {
    match modified {
        Some(_) => RECENT_REASON,
        None => "waktu ubahnya belum diketahui",
    }
}

/// Kumpulkan alasan yang syaratnya terpenuhi.
fn doubts<const N: usize>(list: [(bool, &str); N]) -> Vec<String> {
    list.into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, why)| why.to_string())
        .collect()
}

/// Program yang memang berjalan tanpa induk: sesi terminal, basis data, mesin
/// virtual, dan penyimpan kunci. Menghentikannya bisa membuang pekerjaan.
const SERVICES: &[&str] = &[
    "tmux",
    "screen",
    "zellij",
    "mosh-server",
    "ssh",
    "sshd",
    "ssh-agent",
    "gpg-agent",
    "emacs",
    "postgres",
    "mysqld",
    "mariadbd",
    "mongod",
    "redis-server",
    "dockerd",
    "containerd",
    "ollama",
];

/// Perintah kecil yang biasa tertinggal dari skrip.
const SMALL_TOOLS: &[&str] = &["tail", "sleep", "watch", "timeout"];

/// Folder hasil build atau sementara: program di dalamnya buatan alat dev.
fn is_dev_place(exe: &Path) -> bool {
    let path = normalize(exe);
    let folder = ["/target/debug/", "/target/release/", "/node_modules/"];
    let temp = ["/tmp", "/private/tmp"];
    folder.iter().any(|dir| path.contains(dir)) || temp.iter().any(|dir| inside(&path, dir))
}

/// Alat dev bawaan Apple, mis. Python milik Xcode: programnya di dalam bundel
/// aplikasi, tetapi yang menjalankannya user atau agent.
fn is_apple_dev_tool(exe: &Path) -> bool {
    let path = normalize(exe);
    path.contains("/xcode.app/contents/developer/") || path.starts_with("/library/developer/")
}

/// Skrip yang dijalankan milik program terpasang, mis. applet Linux yang
/// ditulis dengan Python. Kata pertama adalah program penerjemahnya.
fn runs_installed_script(cmd: &str) -> bool {
    cmd.split_whitespace().skip(1).any(|arg| {
        let system = ["/usr/", "/Applications/", "/Library/", "/System/"];
        arg.contains(".app/Contents/")
            || !arg.starts_with("/usr/local/") && system.iter().any(|dir| arg.starts_with(dir))
    })
}

/// Ditinggalkan induknya dan bukan bagian dari sistem atau aplikasi.
fn is_abandoned(p: &ProcInfo) -> bool {
    p.flags.stray || p.flags.orphan && is_dev(p) && p.exe.as_deref().is_some_and(is_apple_dev_tool)
}

/// Dinilai dari `p` dan `p.flags` saja.
pub fn process(p: &ProcInfo) -> Verdict {
    if p.pid == std::process::id() {
        return Verdict::danger("ini RilsCleaner sendiri", "RilsCleaner tertutup.");
    }
    if p.flags.session {
        return Verdict::danger(
            "RilsCleaner dijalankan dari proses ini",
            "Sesi Anda dan RilsCleaner ikut tertutup.",
        );
    }
    if let Some(why) = refusal(p.pid, &p.name, p.exe.as_deref()) {
        return Verdict::danger(&why, "Sistem bisa terganggu atau Anda keluar dari sesi.");
    }
    let is = |list: &[&str]| names(p).any(|n| list.contains(&n.as_str()));
    let known =
        is_dev(p) || is_shell(p) || is(SMALL_TOOLS) || p.exe.as_deref().is_some_and(is_dev_place);
    let f = &p.flags;
    let stray = is_abandoned(p);
    let mut why = doubts([
        (!p.own_user, "milik pengguna lain atau sistem"),
        (p.has_window, "punya jendela yang terbuka"),
        (
            !p.window_known && !p.has_window,
            "tidak bisa dipastikan punya jendela atau tidak",
        ),
        (
            p.tty == Some(true),
            "terhubung ke terminal yang masih terbuka",
        ),
        (
            p.own_user && p.tty.is_none(),
            "tidak bisa dipastikan terhubung ke terminal atau tidak",
        ),
        (p.has_children, "masih punya proses anak yang berjalan"),
        (p.recently_busy, "baru saja memakai CPU"),
        (p.autostart, "terdaftar jalan otomatis saat masuk"),
        (
            is(SERVICES),
            "layanan atau sesi yang memang berjalan sendiri",
        ),
        (
            p.own_user && !f.orphan,
            "induknya masih berjalan, atau prosesnya baru dimulai",
        ),
    ]);
    if why.is_empty() {
        why = doubts([
            (!stray, "bagian dari aplikasi yang terpasang"),
            (
                stray && (!known || runs_installed_script(&p.cmd)),
                "programnya tidak dikenali RilsCleaner",
            ),
        ]);
    }
    let safe = "ditinggalkan induknya, tanpa jendela, dan bukan layanan atau auto-start";
    Verdict::from_doubts(why, safe, process_effect(p))
}

fn process_effect(p: &ProcInfo) -> String {
    let mut parts = vec!["Proses berhenti".to_string()];
    if !p.ports.is_empty() {
        let ports: Vec<_> = p.ports.iter().map(u16::to_string).collect();
        parts.push(format!("port {} tidak melayani lagi", ports.join(", ")));
    }
    parts.push(
        if p.has_window {
            "pekerjaan yang belum disimpan di jendelanya hilang"
        } else {
            "pekerjaan yang belum selesai terputus"
        }
        .into(),
    );
    if p.autostart {
        parts.push("akan berjalan lagi saat Anda masuk berikutnya".into());
    }
    parts.join("; ") + "."
}

/// Induk `p` dan aplikasi yang menjalankannya.
pub fn launched_by(p: &ProcInfo, by_pid: &HashMap<u32, &ProcInfo>) -> String {
    let parent = |p: &ProcInfo| {
        by_pid
            .get(&p.ppid?)
            .copied()
            // PID induk yang sudah mati bisa dipakai ulang proses lain.
            .filter(|parent| parent.pid > 1 && parent.start_time <= p.start_time)
    };
    let label = |p: &ProcInfo| format!("{} ({})", p.name, p.pid);
    const STOPPED: &str = "induknya sudah berhenti";
    if is_abandoned(p) {
        return STOPPED.into();
    }
    let Some(first) = parent(p) else {
        return match p.ppid {
            None => "tidak diketahui",
            Some(0 | 1) => "sistem",
            Some(_) if p.start_time == 0 => "tidak diketahui",
            Some(_) => STOPPED,
        }
        .into();
    };
    let is_app = |p: &ProcInfo| {
        let bundled = |exe: &Path| exe.to_string_lossy().contains(".app/Contents/MacOS/");
        p.has_window || p.exe.as_deref().is_some_and(bundled)
    };
    let mut app = Some(first);
    for _ in 0..32 {
        match app {
            Some(p) if !is_app(p) => app = parent(p),
            _ => break,
        }
    }
    match app.filter(|app| is_app(app) && app.pid != first.pid) {
        Some(app) => format!("{}, dari {}", label(first), label(app)),
        None => label(first),
    }
}

/// Akibat menghapus path yang dilindungi.
const SYSTEM_EFFECT: &str = "Sistem atau data Anda bisa rusak.";

pub struct FileFacts<'a> {
    pub path: &'a Path,
    pub kind: FileKind,
    pub modified: Option<SystemTime>,
    /// `None` bila pemakainya belum diperiksa.
    pub users: Option<&'a Users>,
    /// Alasan dari `safety::is_protected_path`.
    pub protected: Option<&'a str>,
    pub copy: Copy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Copy {
    /// Bukan dari pencarian duplikat.
    No,
    /// Salinan yang sebaiknya disisakan.
    Original,
    /// `kept`: ada salinan lain yang disisakan di tempat yang layak
    /// ([`is_lasting_copy`]).
    Duplicate { kept: bool },
}

/// Salinan di sini boleh diandalkan sebagai satu-satunya yang tersisa: bukan di
/// cache, folder sementara, atau folder yang isinya diatur aplikasi.
pub fn is_lasting_copy(path: &Path, home: Option<&Path>) -> bool {
    !in_managed_folder(path, home)
}

pub fn file(f: &FileFacts, home: Option<&Path>, now: SystemTime) -> Verdict {
    if let Some(why) = f.protected {
        return Verdict::danger(why, SYSTEM_EFFECT);
    }
    let mut why = Vec::new();
    match f.users {
        None => why.push("pemakainya belum diperiksa".into()),
        Some([]) => {}
        Some(users) => why.push(used_reason(users)),
    }
    let recent = is_recent(f.modified, now);
    if f.copy != Copy::No {
        why.extend(doubts([
            (
                f.copy == Copy::Original,
                "sebaiknya salinan ini yang disisakan",
            ),
            (f.copy == Copy::Duplicate { kept: false }, NO_KEPT_COPY),
            (
                in_managed_folder(f.path, home)
                    && !home.is_some_and(|home| in_user_cache(f.path, home)),
                "di folder yang diatur aplikasi atau alat, jadi mungkin dibutuhkan",
            ),
            (recent, recent_reason(f.modified)),
        ]));
        return Verdict::from_doubts(
            why,
            "isinya sama persis dengan salinan yang disisakan",
            "Salinan ini hilang; isinya tetap ada di salinan yang disisakan.",
        );
    }
    let cache = home.is_some_and(|home| in_user_cache(f.path, home));
    let (doubt, effect) = match f.kind {
        _ if cache => (
            "",
            "Cache dibuat atau diunduh ulang otomatis; aplikasinya mungkin sedikit lambat saat \
             pertama dibuka.",
        ),
        FileKind::Dependency | FileKind::BuildArtifact => (
            "bagian dari hasil build atau dependensi; hapus sekaligus lewat Artefak Build",
            "Proyeknya bisa rusak sampai dibangun atau dipasang ulang.",
        ),
        FileKind::Database => (
            "basis data, mungkin milik aplikasi yang masih dipakai",
            "Data di dalamnya hilang; aplikasi pemiliknya bisa rusak.",
        ),
        FileKind::Log => (
            "catatan yang mungkin masih Anda perlukan",
            "Riwayat di dalamnya hilang; aplikasinya tetap berjalan.",
        ),
        _ => (
            "mungkin data Anda dan tidak bisa dibuat ulang otomatis",
            "File ini hilang; tidak ada yang membuatnya ulang.",
        ),
    };
    why.extend(doubts([
        (!cache, doubt),
        (recent, recent_reason(f.modified)),
    ]));
    Verdict::from_doubts(why, "cache yang dibuat ulang otomatis", effect)
}

fn in_user_cache(path: &Path, home: &Path) -> bool {
    let caches = ["Library/Caches", ".cache"].map(|dir| normalize(&home.join(dir)));
    let path = normalize(path);
    caches.iter().any(|dir| inside(&path, dir))
}

/// `path` di dalam folder yang isinya diatur aplikasi atau alat: data aplikasi,
/// folder tersembunyi, dependensi, bundel, pustaka media, atau folder
/// sementara. Salinan di sana biasanya memang dibutuhkan atau bisa hilang
/// sendiri, jadi user harus memilihnya sendiri.
fn in_managed_folder(path: &Path, home: Option<&Path>) -> bool {
    const BUNDLES: &[&str] = &[
        ".app",
        ".photoslibrary",
        ".photolibrary",
        ".migratedphotolibrary",
        ".aplibrary",
        ".lrlibrary",
        ".lrdata",
        ".lrcat",
        ".lrcat-data",
        ".framework",
        ".bundle",
        ".fcpbundle",
        ".imovielibrary",
        ".logicx",
        ".band",
        ".musiclibrary",
        ".tvlibrary",
        ".xcodeproj",
        ".xcworkspace",
        ".dtbase2",
        ".sparsebundle",
    ];
    /// Isinya diatur sistem atau bisa dibuang kapan saja.
    const SYSTEM: &[&str] = &["/Library", "/tmp", "/private", "/var", "C:/ProgramData"];
    let Some(home) = home else {
        return true;
    };
    let homes = [Some(home.to_path_buf()), resolve(home)];
    let app_data: Vec<String> = homes
        .iter()
        .flatten()
        .flat_map(|home| ["Library", "AppData"].map(|name| normalize(&home.join(name))))
        .collect();
    [Some(path.to_path_buf()), resolve(path)]
        .iter()
        .flatten()
        .any(|path| {
            let text = normalize(path);
            let at_home = homes.iter().flatten().any(|h| inside(&text, &normalize(h)));
            let temp = [normalize(&std::env::temp_dir())];
            let system = SYSTEM.iter().map(|dir| normalize(Path::new(dir)));
            !at_home && system.chain(temp).any(|dir| inside(&text, &dir))
                || path.ancestors().any(|entry| {
                    let name = entry.file_name().unwrap_or_default().to_string_lossy();
                    let name = name.to_lowercase();
                    BUNDLES.iter().any(|end| name.ends_with(end))
                })
                || app_data.iter().any(|dir| inside(&text, dir))
                || path.ancestors().skip(1).any(|dir| {
                    let name = dir.file_name().unwrap_or_default().to_string_lossy();
                    let name = name.to_lowercase();
                    name.starts_with('.') || name == "node_modules"
                })
        })
}

/// Pemanggil sudah menjalankan `mark_in_use` (dan `mark_opened` untuk sisa
/// agent).
pub fn artifact(art: &Artifact, home: Option<&Path>, now: SystemTime) -> Verdict {
    use ArtifactKind::*;
    // Alat di folder tersembunyi home (mis. `~/.npm`) dipakai semua proyek.
    let in_hidden_home = home.is_none_or(|home| {
        let (path, home) = (normalize(&art.path), normalize(home));
        path.strip_prefix(&home)
            .is_some_and(|rest| rest.starts_with("/."))
    });
    let agent = matches!(art.kind, AgentScratch | TempTest);
    // Sesi yang sudah selesai cukup diam sebentar; yang tidak diketahui sehari.
    let ended = matches!(art.session, Some(AgentSession::Ended { .. }));
    let (quiet, quiet_reason) = if ended {
        (60 * 60, "diubah kurang dari 1 jam lalu")
    } else {
        (24 * 60 * 60, "diubah kurang dari 24 jam lalu")
    };
    let idle = art
        .last_used
        .and_then(|time| now.duration_since(time).ok())
        .is_some_and(|age| age > Duration::from_secs(quiet));
    let mut why = Vec::new();
    if !art.users.is_empty() {
        why.push(used_reason(&art.users));
    }
    why.extend(doubts([
        (
            art.in_use && art.users.is_empty() && !agent,
            "sedang dipakai",
        ),
        (
            in_hidden_home && art.kind != GlobalCache,
            "bagian dari alat yang terpasang di folder home",
        ),
        (
            art.kind == PythonVenv && !has_python_manifest(&art.project),
            "tidak ada daftar paket di sebelahnya, jadi sulit dibuat ulang",
        ),
        (agent && !idle, quiet_reason),
        (
            agent && !art.opened_checked && art.users.is_empty(),
            "pemakainya belum diperiksa",
        ),
        (
            agent && idle && !ended && !is_clearly_abandoned(art, now),
            "namanya bisa jadi folder buatan Anda sendiri",
        ),
    ]));
    let (safe, effect) = match art.kind {
        CargoTarget => (
            "hasil build yang bisa dibuat ulang",
            "target: cargo build berikutnya membangun ulang dari awal, jadi lebih lama.",
        ),
        NodeModules => (
            "dependensi yang bisa dipasang ulang",
            "node_modules: jalankan npm install lagi untuk membangun ulang.",
        ),
        PythonVenv => (
            "lingkungan yang bisa dibuat ulang dari daftar paketnya",
            "venv: buat lagi lalu pasang ulang paketnya dengan pip install.",
        ),
        PyCache | ToolCache => (
            "cache yang dibuat ulang otomatis",
            "Cache dibuat ulang otomatis; jalan pertama sedikit lebih lambat.",
        ),
        GradleBuild => (
            "hasil build yang bisa dibuat ulang",
            "Build Gradle berikutnya mulai dari awal, jadi lebih lama.",
        ),
        GlobalCache => (
            "cache unduhan yang diisi ulang otomatis",
            "Paket diunduh ulang saat dibutuhkan; build pertama butuh internet dan lebih lama.",
        ),
        AgentScratch if ended => (
            "sisa sesi Claude yang sudah selesai",
            "Catatan dan file sementara sesi itu hilang; proyek Anda tidak berubah.",
        ),
        AgentScratch => (
            "sisa sesi agent yang diam lebih dari 24 jam",
            "Catatan dan file sementara sesi agent itu hilang; proyek Anda tidak berubah.",
        ),
        TempTest => (
            "sisa test yang diam lebih dari 24 jam",
            "File sementara test hilang; test membuatnya lagi saat dijalankan.",
        ),
    };
    Verdict::from_doubts(why, safe, effect)
}

fn has_python_manifest(project: &Path) -> bool {
    [
        "requirements.txt",
        "pyproject.toml",
        "Pipfile",
        "setup.py",
        "environment.yml",
    ]
    .iter()
    .any(|name| project.join(name).is_file())
}

/// Folder yang selalu diisi ulang aplikasinya sendiri.
fn is_regenerable(path: &Path) -> bool {
    let names: Vec<_> = path.components().map(|c| c.as_os_str()).collect();
    let library = ["Caches", "Logs", "Saved Application State"];
    names
        .windows(2)
        .any(|pair| pair[0] == "Library" && library.iter().any(|dir| pair[1] == *dir))
        || names.iter().any(|name| *name == ".cache")
}

/// Sisa aplikasi yang masih terpasang. `running`: prosesnya masih berjalan,
/// `None` bila belum diketahui; `claimed`: lebih mungkin milik aplikasi lain.
pub fn leftover(
    path: &Path,
    claimed: bool,
    running: Option<bool>,
    protected: Option<&str>,
) -> Verdict {
    if let Some(why) = protected {
        return Verdict::danger(why, SYSTEM_EFFECT);
    }
    let regenerable = is_regenerable(path);
    let container = is_app_data(path);
    let why = doubts([
        (claimed, "mungkin milik aplikasi lain"),
        (container, CONTAINER_REASON),
        (
            !regenerable && !container,
            "data atau setelan aplikasi, mungkin berisi pekerjaan Anda",
        ),
        (running == Some(true), "aplikasinya sedang berjalan"),
        (
            running.is_none(),
            "belum diketahui apakah aplikasinya sedang berjalan",
        ),
    ]);
    let effect = if regenerable {
        "Cache dibuat ulang otomatis; aplikasi mungkin sedikit lambat saat pertama dibuka."
    } else {
        "Setelan dan data aplikasi ini hilang; aplikasinya mulai dari awal."
    };
    Verdict::from_doubts(why, "cache atau catatan yang dibuat ulang otomatis", effect)
}

/// Bundle atau folder program yang ikut dihapus saat mencopot aplikasi.
pub fn installed_app(running: bool) -> Verdict {
    let why = doubts([
        (true, "aplikasi ini masih terpasang"),
        (running, "aplikasinya sedang berjalan"),
    ]);
    Verdict::from_doubts(
        why,
        "",
        "Aplikasi tidak bisa dibuka lagi sampai dipasang ulang.",
    )
}

pub struct OrphanFacts<'a> {
    pub path: &'a Path,
    /// Pencopotan aplikasinya tercatat di log, jadi bukan sekadar tebakan.
    pub confirmed: bool,
    /// Waktu ubah terbaru di antara semua isinya; `None` bila belum dihitung.
    pub modified: Option<SystemTime>,
    pub users: &'a Users,
    pub protected: Option<&'a str>,
}

pub fn orphan(o: &OrphanFacts, now: SystemTime) -> Verdict {
    if let Some(why) = o.protected {
        return Verdict::danger(why, SYSTEM_EFFECT);
    }
    let mut why = doubts([
        (
            !o.confirmed,
            "mungkin: pemiliknya hanya ditebak dari namanya",
        ),
        (is_app_data(o.path), CONTAINER_REASON),
        (is_recent(o.modified, now), recent_reason(o.modified)),
    ]);
    if !o.users.is_empty() {
        why.push(used_reason(o.users));
    }
    Verdict::from_doubts(
        why,
        "aplikasinya sudah dicopot lewat RilsCleaner dan tidak ada prosesnya",
        "Data dan setelan aplikasi itu hilang; bila dipasang lagi, mulai dari awal.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procs::classify;
    use Safety::*;

    fn stray(name: &str, exe: &str) -> ProcInfo {
        ProcInfo {
            pid: 4242,
            ppid: Some(1),
            name: name.into(),
            exe: Some(exe.into()),
            own_user: true,
            window_known: true,
            tty: Some(false),
            age_secs: 4000,
            start_time: 100,
            ..Default::default()
        }
    }

    fn judge(mut p: ProcInfo) -> Verdict {
        p.flags = classify(&p, false);
        process(&p)
    }

    #[test]
    fn process_table() {
        let node = || stray("node", "/opt/homebrew/bin/node");
        let level = |p| judge(p).level;
        let table: Vec<(&str, ProcInfo, Safety)> = vec![
            ("dev server yatim", node(), Aman),
            ("skrip shell yatim", stray("bash", "/bin/bash"), Aman),
            #[cfg(target_os = "macos")]
            (
                "dev server dengan Python Xcode",
                ProcInfo {
                    cmd: "Python -m http.server 3000".into(),
                    ..stray(
                        "Python",
                        "/Applications/Xcode.app/Contents/Developer/Library/Python.app/Contents/MacOS/Python",
                    )
                },
                Aman,
            ),
            ("tail tertinggal", stray("tail", "/usr/bin/tail"), Aman),
            (
                "binary hasil build",
                stray("app", "/Users/a/dev/x/target/debug/app"),
                Aman,
            ),
            (
                "ada jendela",
                ProcInfo {
                    has_window: true,
                    ..node()
                },
                HatiHati,
            ),
            (
                "jendela tidak terbaca",
                ProcInfo {
                    window_known: false,
                    ..node()
                },
                HatiHati,
            ),
            (
                "terminal terbuka",
                ProcInfo {
                    tty: Some(true),
                    ..node()
                },
                HatiHati,
            ),
            (
                "terminal tidak terbaca",
                ProcInfo {
                    tty: None,
                    ..node()
                },
                HatiHati,
            ),
            (
                "punya anak",
                ProcInfo {
                    has_children: true,
                    ..node()
                },
                HatiHati,
            ),
            (
                "sedang bekerja",
                ProcInfo {
                    recently_busy: true,
                    ..node()
                },
                HatiHati,
            ),
            (
                "auto-start",
                ProcInfo {
                    autostart: true,
                    ..node()
                },
                HatiHati,
            ),
            (
                "user lain",
                ProcInfo {
                    own_user: false,
                    ..node()
                },
                HatiHati,
            ),
            (
                "baru dimulai",
                ProcInfo {
                    age_secs: 5,
                    ..node()
                },
                HatiHati,
            ),
            (
                "skrip program terpasang",
                ProcInfo {
                    cmd: "python3 /usr/bin/blueman-applet".into(),
                    ..stray("python3", "/usr/bin/python3")
                },
                HatiHati,
            ),
            (
                "tidak dikenal",
                stray("xyz", "/Users/a/.local/share/xyz"),
                HatiHati,
            ),
            ("tanpa data apa pun", ProcInfo::default(), Bahaya),
            ("tmux", stray("tmux", "/opt/homebrew/bin/tmux"), HatiHati),
            (
                "aplikasi",
                stray("X", "/Applications/X.app/Contents/MacOS/X"),
                HatiHati,
            ),
            (
                "aplikasi bawaan",
                stray(
                    "Terminal",
                    "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal",
                ),
                HatiHati,
            ),
            ("inti sistem", stray("WindowServer", "/x/y"), Bahaya),
            (
                "daemon sistem",
                stray("cfprefsd", "/usr/sbin/cfprefsd"),
                Bahaya,
            ),
            (
                "Dock",
                stray(
                    "Dock",
                    "/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock",
                ),
                Bahaya,
            ),
        ];
        for (what, p, expected) in table {
            assert_eq!(level(p), expected, "{what}");
        }
        let mut live = node();
        live.ports = vec![3000];
        live.ppid = Some(50);
        live.flags = classify(&live, true);
        assert!(live.flags.agent_leftover);
        assert_eq!(process(&live).level, HatiHati, "dev server yang dipakai");
        let mut session = node();
        session.flags.session = true;
        assert_eq!(process(&session).level, Bahaya);
        let own = stray("rilscleaner", "/x/rilscleaner");
        let own = ProcInfo {
            pid: std::process::id(),
            ..own
        };
        assert_eq!(level(own), Bahaya);
    }

    #[test]
    fn unknown_is_never_safe() {
        assert_eq!(Verdict::default().level, HatiHati);
        let blank = ProcInfo {
            pid: 4242,
            ..Default::default()
        };
        assert_eq!(process(&blank).level, HatiHati);
        assert_eq!(judge(blank).level, HatiHati);
    }

    #[test]
    fn process_effect_names_ports_windows_and_autostart() {
        let mut p = stray("node", "/opt/homebrew/bin/node");
        assert_eq!(
            process_effect(&p),
            "Proses berhenti; pekerjaan yang belum selesai terputus."
        );
        p.ports = vec![3000, 9229];
        p.has_window = true;
        p.autostart = true;
        let text = process_effect(&p);
        assert!(text.contains("port 3000, 9229 tidak melayani lagi"));
        assert!(text.contains("belum disimpan di jendelanya hilang"));
        assert!(text.contains("berjalan lagi"));
    }

    #[test]
    fn launcher_is_the_parent_and_its_app() {
        let proc = |pid, ppid, name: &str, exe: &str| ProcInfo {
            pid,
            ppid: Some(ppid),
            start_time: pid.into(),
            ..stray(name, exe)
        };
        let app = proc(5, 1, "Terminal", "/A/Terminal.app/Contents/MacOS/Terminal");
        let shell = proc(6, 5, "zsh", "/bin/zsh");
        let node = proc(7, 6, "node", "/x/node");
        // Induknya lebih muda: PID-nya sudah dipakai ulang.
        let reused = ProcInfo {
            start_time: 1,
            ..proc(8, 7, "x", "/x/x")
        };
        let by_pid: HashMap<u32, &ProcInfo> = [&app, &shell, &node, &reused]
            .into_iter()
            .map(|p| (p.pid, p))
            .collect();
        assert_eq!(launched_by(&node, &by_pid), "zsh (6), dari Terminal (5)");
        assert_eq!(launched_by(&shell, &by_pid), "Terminal (5)");
        assert_eq!(launched_by(&app, &by_pid), "sistem");
        assert_eq!(launched_by(&reused, &by_pid), "induknya sudah berhenti");
        let unread = ProcInfo {
            start_time: 0,
            ..reused.clone()
        };
        assert_eq!(launched_by(&unread, &by_pid), "tidak diketahui");
        let orphan = ProcInfo {
            ppid: None,
            ..unread
        };
        assert_eq!(launched_by(&orphan, &by_pid), "tidak diketahui");
        let mut left = proc(9, 1, "node", "/x/node");
        left.flags.stray = true;
        assert_eq!(launched_by(&left, &by_pid), "induknya sudah berhenti");
    }

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    const HOME: &str = "/home/saya";

    #[test]
    fn file_table() {
        let now = SystemTime::now();
        let user = [(12, "tail".to_string())];
        let none: &Users = &[];
        let check = |path: &str, days: u32, users: Option<&Users>, copy, protected| {
            let facts = FileFacts {
                path: Path::new(path),
                kind: crate::identify::kind_of(Path::new(path)),
                modified: Some(now - days * DAY),
                users,
                protected,
                copy,
            };
            file(&facts, Some(Path::new(HOME)), now).level
        };
        let no = Copy::No;
        let dupe = Copy::Duplicate { kept: true };
        let last = Copy::Duplicate { kept: false };
        for (path, days, users, copy, protected, expected) in [
            ("/home/saya/.cache/x/a.bin", 40, Some(none), no, None, Aman),
            (
                "/home/saya/.cache/x/a.bin",
                3,
                Some(none),
                no,
                None,
                HatiHati,
            ),
            (
                "/home/saya/.cache/x/a.bin",
                40,
                Some(&user[..]),
                no,
                None,
                HatiHati,
            ),
            ("/home/saya/.cache/x/a.bin", 40, None, no, None, HatiHati),
            (
                "/home/saya/Library/Caches/a",
                40,
                Some(none),
                no,
                None,
                Aman,
            ),
            (
                "/home/saya/Documents/a.pdf",
                400,
                Some(none),
                no,
                None,
                HatiHati,
            ),
            (
                "/home/saya/Downloads/a.iso",
                400,
                Some(none),
                no,
                None,
                HatiHati,
            ),
            (
                "/home/saya/x/node_modules/a",
                400,
                Some(none),
                no,
                None,
                HatiHati,
            ),
            ("/home/saya/x/a.sqlite", 400, Some(none), no, None, HatiHati),
            ("/home/saya/D/a.jpg", 40, Some(none), dupe, None, Aman),
            ("/home/saya/D/a.jpg", 40, Some(none), last, None, HatiHati),
            (
                "/home/saya/Library/Caches/a",
                40,
                Some(none),
                dupe,
                None,
                Aman,
            ),
            (
                "/home/saya/Library/Caches/a",
                40,
                Some(none),
                last,
                None,
                HatiHati,
            ),
            ("/home/saya/D/a.jpg", 1, Some(none), dupe, None, HatiHati),
            ("/home/saya/D/a.jpg", 400, None, dupe, None, HatiHati),
            (
                "/home/saya/D/a.jpg",
                400,
                Some(&user[..]),
                dupe,
                None,
                HatiHati,
            ),
            (
                "/home/saya/D/a.jpg",
                400,
                Some(none),
                Copy::Original,
                None,
                HatiHati,
            ),
            (
                "/home/saya/.config/a",
                400,
                Some(none),
                dupe,
                None,
                HatiHati,
            ),
            (
                "/usr/x",
                400,
                Some(none),
                dupe,
                Some("folder sistem"),
                Bahaya,
            ),
        ] {
            let level = check(path, days, users, copy, protected);
            assert_eq!(level, expected, "{path} {days} {copy:?} {users:?}");
        }
    }

    #[test]
    fn copies_in_managed_folders_are_doubtful() {
        let home = Path::new(HOME);
        for path in [
            "/home/saya/Library/Application Support/x/a.bin",
            "/home/saya/.config/x/a.bin",
            "/home/saya/dev/app/node_modules/x/a.bin",
            "/home/saya/dev/app/.git/objects/a.bin",
            "/Applications/X.app/Contents/a.bin",
            "/home/saya/Pictures/Foto.photoslibrary/originals/a.jpg",
        ] {
            assert!(in_managed_folder(Path::new(path), Some(home)), "{path}");
        }
        for name in [
            "a.framework",
            "a.bundle",
            "a.fcpbundle",
            "a.imovielibrary",
            "a.logicx",
            "a.band",
            "a.musiclibrary",
            "a.tvlibrary",
            "a.xcodeproj",
            "a.xcworkspace",
            "a.lrdata",
            "a.dtBase2",
            "a.sparsebundle",
        ] {
            let path = home.join("Documents").join(name).join("x/a.bin");
            assert!(in_managed_folder(&path, Some(home)), "{name}");
        }
        let catalog = home.join("Pictures/Foto.lrcat");
        assert!(in_managed_folder(&catalog, Some(home)));
        for path in [
            "/tmp/a.bin",
            "/var/folders/x/a.bin",
            "/Library/Caches/a.bin",
        ] {
            assert!(!is_lasting_copy(Path::new(path), Some(home)), "{path}");
        }
        for path in ["/home/saya/Documents/.a.bin", "/home/saya/Downloads/a.bin"] {
            assert!(!in_managed_folder(Path::new(path), Some(home)), "{path}");
            assert!(in_managed_folder(Path::new(path), None));
        }
    }

    #[test]
    fn ended_claude_session_is_safe_after_an_hour() {
        let now = SystemTime::now();
        let judge = |session, minutes: u64| {
            let art = Artifact {
                path: "/tmp/claude-1/-U-a/11111111-2222-3333-4444-555555555555/scratchpad".into(),
                kind: ArtifactKind::AgentScratch,
                project: "/tmp/claude-1/-U-a/11111111-2222-3333-4444-555555555555".into(),
                size: 1,
                last_used: Some(now - Duration::from_secs(minutes * 60)),
                in_use: false,
                users: Vec::new(),
                opened_checked: true,
                session,
            };
            artifact(&art, Some(Path::new(HOME)), now).level
        };
        let ended = || Some(AgentSession::Ended { title: None });
        assert_eq!(judge(ended(), 90), Aman);
        assert_eq!(judge(ended(), 30), HatiHati);
        assert_eq!(judge(None, 90), HatiHati, "pemilik tidak diketahui");
    }

    #[test]
    fn artifact_table() {
        use ArtifactKind::*;
        let now = SystemTime::now();
        let hours = |h: u32| Some(now - h * DAY / 24);
        let check = |path: &str, kind, last_used, in_use| {
            let art = Artifact {
                path: path.into(),
                kind,
                project: Path::new(path).parent().unwrap().into(),
                size: 1,
                last_used,
                in_use,
                users: Vec::new(),
                opened_checked: true,
                session: None,
            };
            artifact(&art, Some(Path::new(HOME)), now).level
        };
        let pad = "/tmp/claude-1/s/12345678/scratchpad";
        for (path, kind, used, in_use, expected) in [
            (
                "/home/saya/dev/app/target",
                CargoTarget,
                hours(1),
                false,
                Aman,
            ),
            (
                "/home/saya/dev/app/target",
                CargoTarget,
                hours(1),
                true,
                HatiHati,
            ),
            (
                "/home/saya/dev/a/node_modules",
                NodeModules,
                None,
                false,
                Aman,
            ),
            (
                "/home/saya/.npm/_npx/1/node_modules",
                NodeModules,
                None,
                false,
                HatiHati,
            ),
            (
                "/home/saya/.claude/skills/x/node_modules",
                NodeModules,
                None,
                false,
                HatiHati,
            ),
            // Tanpa requirements.txt di sebelahnya.
            ("/home/saya/dev/a/venv", PythonVenv, None, false, HatiHati),
            ("/home/saya/.npm/_cacache", GlobalCache, None, false, Aman),
            (
                "/home/saya/Library/Caches/pip",
                GlobalCache,
                None,
                true,
                HatiHati,
            ),
            (pad, AgentScratch, hours(2), false, HatiHati),
            (pad, AgentScratch, None, false, HatiHati),
            (pad, AgentScratch, hours(25), false, Aman),
            ("/tmp/codex-notes", TempTest, hours(100), false, HatiHati),
            ("/tmp/tmp.aB3dE6", TempTest, hours(2), false, HatiHati),
            ("/tmp/tmp.aB3dE6", TempTest, hours(25), false, Aman),
        ] {
            assert_eq!(check(path, kind, used, in_use), expected, "{path} {used:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("requirements.txt"), "x").unwrap();
        assert!(has_python_manifest(dir.path()));
    }

    #[test]
    fn every_artifact_kind_explains_its_effect() {
        use ArtifactKind::*;
        let mut art = Artifact {
            path: "/home/saya/dev/a/x".into(),
            kind: NodeModules,
            project: "/home/saya/dev/a".into(),
            size: 1,
            last_used: None,
            in_use: true,
            users: vec![(9, "node".into())],
            opened_checked: true,
            session: None,
        };
        let home = Some(Path::new(HOME));
        let verdict = artifact(&art, home, SystemTime::now());
        assert!(verdict.effect.contains("npm install"));
        assert_eq!(verdict.reasons, ["sedang dipakai node (9)"]);
        for kind in [
            CargoTarget,
            PythonVenv,
            PyCache,
            ToolCache,
            GradleBuild,
            GlobalCache,
            AgentScratch,
            TempTest,
        ] {
            art.kind = kind;
            let verdict = artifact(&art, home, SystemTime::now());
            assert!(verdict.effect.ends_with('.') && !verdict.reasons.is_empty());
        }
    }

    #[test]
    fn leftover_table() {
        let check = |path: &str, claimed, running| {
            leftover(Path::new(path), claimed, Some(running), None).level
        };
        for (path, claimed, running, expected) in [
            ("/U/a/Library/Caches/com.a.b", false, false, Aman),
            ("/U/a/Library/Logs/B", false, false, Aman),
            ("/U/a/Library/Caches/com.a.b", false, true, HatiHati),
            ("/U/a/Library/Caches/com.a.b", true, false, HatiHati),
            ("/U/a/Library/Application Support/B", false, false, HatiHati),
            ("/U/a/Library/Containers/com.a.b", false, false, HatiHati),
            (
                "/U/a/Library/Preferences/com.a.b.plist",
                false,
                false,
                HatiHati,
            ),
        ] {
            assert_eq!(check(path, claimed, running), expected, "{path}");
        }
        let blocked = leftover(
            Path::new("/usr/x"),
            false,
            Some(false),
            Some("folder sistem"),
        );
        assert_eq!(blocked.level, Bahaya);
        let cache = Path::new("/U/a/Library/Caches/com.a.b");
        assert_eq!(leftover(cache, false, None, None).level, HatiHati);
        assert_eq!(installed_app(false).level, HatiHati);
    }

    #[test]
    fn orphan_table() {
        let now = SystemTime::now();
        let user = [(3, "Helper".to_string())];
        let check = |path: &str, confirmed, modified, users: &Users| {
            let facts = OrphanFacts {
                path: Path::new(path),
                confirmed,
                modified,
                users,
                protected: None,
            };
            orphan(&facts, now).level
        };
        let support = "/U/a/Library/Application Support/com.a.b";
        let old = Some(now - 31 * DAY);
        assert_eq!(check(support, true, old, &[]), Aman);
        assert_eq!(check(support, false, old, &[]), HatiHati);
        assert_eq!(check(support, true, old, &user), HatiHati);
        for recent in [None, Some(now + DAY), Some(now - 29 * DAY)] {
            assert_eq!(check(support, true, recent, &[]), HatiHati);
        }
        if cfg!(target_os = "macos") {
            for dir in ["Containers", "Group Containers"] {
                let path = format!("/U/a/Library/{dir}/com.a.b");
                assert_eq!(check(&path, true, old, &[]), HatiHati);
            }
        }
    }

    #[test]
    fn losing_the_kept_copy_downgrades_and_empty_is_not_unused() {
        let mut verdict = Verdict::from_doubts(Vec::new(), "aman", "x");
        assert!(verdict.is_safe());
        verdict = verdict.without_kept_copy();
        assert_eq!(verdict.level, HatiHati);
        assert_eq!(verdict.reasons, [NO_KEPT_COPY]);
        assert_eq!(users_text(None), "belum diperiksa");
        assert_eq!(users_text(Some(&[])), "tidak terdeteksi");
        let many: Vec<_> = (1..=5).map(|pid| (pid, "n".to_string())).collect();
        assert_eq!(users_text(Some(&many)), "n (1), n (2), n (3) +2");
        assert!(removal_effect(true).contains("tidak bisa dikembalikan"));
        assert!(removal_effect(false).contains(TRASH));
    }
}
