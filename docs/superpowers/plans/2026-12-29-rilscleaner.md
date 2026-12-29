# RilsCleaner Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Aplikasi desktop Rust lintas OS dengan tiga tab — Uninstaller paksa, File Besar, Monitor proses (RAM/CPU/GPU) — yang menandai proses sisa AI agent dan menghapus/menghentikan secara aman.

**Architecture:** Crate library `rilscleaner` berisi modul inti murni yang dites unit (safety, procs, files, apps, remove, ports, gpu); binary `rilscleaner` adalah GUI eframe/egui tipis di atasnya. Kerja berat (scan, snapshot) di thread latar, hasil dikirim lewat `std::sync::mpsc`; UI mem-poll setiap frame.

**Tech Stack:** Rust 2024, eframe 0.29, sysinfo, trash, walkdir, dirs, anyhow, blake3, tempfile (dev). Win: windows-sys (Restart Manager). Opsional: nvml-wrapper (fitur `nvidia`).

**Spec:** `docs/superpowers/specs/2026-12-29-rilscleaner-design.md`

## Global Constraints

- Nama crate & binary: `rilscleaner`; nama tampilan: `RilsCleaner`. Teks UI berbahasa Indonesia.
- File tersembunyi dan file duplikat ikut dipindai dan bisa dihapus lewat alur `remove_paths` + `Confirm` yang sama (pemindai tidak pernah melewati dotfile).
- Hapus bawaan → Trash/Recycle Bin; hapus permanen hanya bila user mencentang opsi eksplisit.
- Path & proses yang dilindungi tidak pernah dihapus/dihentikan — ditegakkan di modul inti (`safety`), bukan di GUI.
- Setiap aksi paksa melalui dialog konfirmasi berisi: jumlah file, total ukuran, daftar proses yang akan dihentikan.
- Hentikan proses: SIGTERM → tunggu 2 detik → SIGKILL (Windows: TerminateProcess).
- Elevasi hanya per aksi: macOS `osascript ... with administrator privileges`, Linux `pkexec`, Windows `runas`.
- Batas bawaan File Besar: 500 MB. Proses yatim: induk = PID 1/launchd/init (atau induk tidak ada), milik user saat ini, umur > 120 detik.
- Nama proses dev untuk filter "Sisa agent": node, python, python3, cargo, rustc, deno, bun, java, ruby, go, npm, pnpm, yarn, uvicorn, gunicorn, vite, next-server, esbuild, playwright, chromedriver.
- macOS: tidak ada GPU per proses; tampilkan total saja.
- Profil release sama dengan rilshub (opt-level "z", lto, strip, codegen-units 1, panic "abort").

## Review Focus

1. **Symlink di dalam folder yang dipindai/dihapus** — scanner tidak mengikuti symlink, dan penghapusan symlink hanya menghapus link-nya, bukan targetnya. → test di Task 2 & Task 5.
2. **Folder tanpa izin baca saat scan** — dilewati, scan tetap lanjut dan jumlah yang dilewati dilaporkan. → test di Task 5.
3. **Proses keburu berhenti di antara daftar dan klik "Hentikan"** — hasilnya `KillOutcome::AlreadyGone`, bukan error/panic. → test di Task 3.
4. **Nama aplikasi generik ("Notes", "Mail") cocok ke folder lain** — pencocokan sisa wajib sama persis dengan bundle id, atau komponen nama sama persis (tidak case-sensitive), tidak pernah substring. → test di Task 6.
5. **Daftar hapus berisi path terlindung atau path di luar home yang tidak diharapkan** — item itu ditolak dengan alasan, sisanya tetap diproses. → test di Task 2.

---

## File Structure

```
Cargo.toml
src/lib.rs            — pub mod list
src/main.rs           — eframe::run_native, ikon jendela
src/util.rs           — human_size
src/safety.rs         — aturan lindung path & proses
src/remove.rs         — hapus ke trash/permanen + elevasi
src/procs.rs          — snapshot proses, klasifikasi, kill
src/ports.rs          — port listen per PID
src/gpu.rs            — penggunaan GPU total/per proses
src/files.rs          — scan file besar, siapa yang membuka file
src/apps.rs           — daftar aplikasi terpasang & pencarian sisa
src/gui/mod.rs        — App, sidebar, tema, dialog konfirmasi
src/gui/monitor.rs    — tab Monitor
src/gui/uninstall.rs  — tab Uninstaller
src/gui/files.rs      — tab File Besar
assets/make_icon.py, assets/icon.png, assets/icon.ico
scripts/install-macos.sh, install-linux.sh, install-windows.ps1
README.md
```

---

### Task 1: Scaffold, util, safety

**Files:**
- Create: `Cargo.toml`, `src/lib.rs`, `src/main.rs` (sementara: membuka jendela kosong "RilsCleaner"), `src/util.rs`, `src/safety.rs`, `.gitignore` (`/target`)

**Interfaces:**
- Produces:
  - `util::human_size(bytes: u64) -> String` (basis 1024, satu desimal: `"1.5 GB"`, `"512 B"`)
  - `safety::is_protected_path(p: &Path) -> Option<&'static str>` — `Some(alasan)` bila dilindungi
  - `safety::is_protected_process(pid: u32, name: &str) -> Option<&'static str>`

- [ ] **Step 1: Tulis test gagal** di `src/util.rs` dan `src/safety.rs` (`#[cfg(test)]`):

```rust
assert_eq!(human_size(512), "512 B");
assert_eq!(human_size(1536), "1.5 KB");
assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GB");

let home = dirs::home_dir().unwrap();
assert!(is_protected_path(&home).is_some());            // home itu sendiri
assert!(is_protected_path(Path::new("/")).is_some());
assert!(is_protected_path(&home.join("Library")).is_some()); // anak langsung home yang standar
assert!(is_protected_path(&home.join("Library/Caches/foo")).is_none());
#[cfg(unix)] assert!(is_protected_path(Path::new("/usr/bin")).is_some());
#[cfg(windows)] assert!(is_protected_path(Path::new(r"C:\Windows\System32")).is_some());
assert!(is_protected_process(1, "launchd").is_some());
assert!(is_protected_process(std::process::id(), "rilscleaner").is_some());
assert!(is_protected_process(4242, "node").is_none());
```

- [ ] **Step 2:** `cargo test` → FAIL (fungsi belum ada).
- [ ] **Step 3: Implementasi.** Path lindung (dibandingkan setelah canonicalize bila ada; prefix): `/`, `/System`, `/usr` (kecuali `/usr/local`), `/bin`, `/sbin`, `/etc`, `/boot`, `/proc`, `/sys`, `/dev`, `/Library/Apple`, `C:\Windows`, `C:\Program Files\WindowsApps`; sama persis: home, anak langsung home yang standar (`Library`, `Documents`, `Desktop`, `Downloads`, `Pictures`, `Music`, `Movies`, `Videos`, `AppData`, `.config`, `.local`, `.cache`), root drive. Proses lindung: pid 0/1/4, pid milik sendiri, nama ∈ {kernel_task, launchd, WindowServer, loginwindow, systemd, init, csrss.exe, wininit.exe, winlogon.exe, services.exe, lsass.exe, smss.exe, explorer.exe, dwm.exe, Xorg, gnome-shell, kwin_x11, kwin_wayland}.
- [ ] **Step 4:** `cargo test` → PASS; `cargo run` membuka jendela.
- [ ] **Step 5:** Commit `feat: scaffold, util, aturan lindung`.

### Task 2: remove

**Files:** Create `src/remove.rs`

**Interfaces:**
- Consumes: `safety::is_protected_path`
- Produces:
  - `enum RemoveMode { Trash, Permanent }`
  - `struct RemoveReport { pub removed: Vec<PathBuf>, pub refused: Vec<(PathBuf, String)>, pub failed: Vec<(PathBuf, String)>, pub freed_bytes: u64 }`
  - `fn remove_paths(paths: &[PathBuf], mode: RemoveMode) -> RemoveReport`
  - `fn remove_paths_elevated(paths: &[PathBuf]) -> anyhow::Result<()>` — penghapusan permanen lewat elevasi OS, untuk path yang `failed` karena PermissionDenied
  - `fn path_size(p: &Path) -> u64` (tidak mengikuti symlink)

- [ ] **Step 1: Tulis test gagal** (tempdir):
  - `permanent_removes_file_and_dir`: file + folder berisi file → keduanya hilang, `freed_bytes` = total ukuran.
  - `refuses_protected_but_continues`: `[home, tmpfile]` → `refused` berisi home, tmpfile terhapus.
  - `symlink_removes_link_not_target` (unix): link → file target di dir lain; setelah hapus, link hilang dan target masih ada.
  - `missing_path_is_failed_not_panic`.
- [ ] **Step 2:** `cargo test remove` → FAIL.
- [ ] **Step 3: Implementasi.** Trash via `trash::delete`; Permanent via `symlink_metadata` → `remove_file`/`remove_dir_all`. Elevasi: tulis daftar path ke file temp, lalu jalankan `osascript -e 'do shell script "..." with administrator privileges'` / `pkexec rm -rf --` / PowerShell `Start-Process -Verb RunAs`; tiap path tetap dicek `is_protected_path` dulu sebelum dimasukkan.
- [ ] **Step 4:** `cargo test remove` → PASS.
- [ ] **Step 5:** Commit `feat: hapus ke trash/permanen dengan pengaman`.

### Task 3: procs

**Files:** Create `src/procs.rs`

**Interfaces:**
- Consumes: `safety::is_protected_process`
- Produces:
  - `struct ProcInfo { pub pid: u32, pub ppid: Option<u32>, pub name: String, pub exe: Option<PathBuf>, pub cmd: String, pub cpu: f32, pub mem: u64, pub gpu: Option<f32>, pub age_secs: u64, pub own_user: bool, pub has_window: bool, pub autostart: bool, pub ports: Vec<u16>, pub flags: ProcFlags }`
  - `struct ProcFlags { pub background: bool, pub autostart: bool, pub unknown: bool, pub orphan: bool, pub agent_leftover: bool, pub protected: bool }`
  - `fn classify(p: &ProcInfo, parent_alive: bool) -> ProcFlags` (murni)
  - `struct Sampler` dengan `fn new() -> Self`, `fn sample(&mut self) -> Snapshot`; `struct Snapshot { pub procs: Vec<ProcInfo>, pub cpu_total: f32, pub mem_used: u64, pub mem_total: u64, pub gpu_total: Option<f32> }`
  - `enum KillOutcome { Stopped, Killed, AlreadyGone, Refused(String), Failed(String) }`
  - `fn kill_process(pid: u32, expected_start_time: u64) -> KillOutcome` (ProcInfo punya `start_time: u64`; beda start time → AlreadyGone)

- [ ] **Step 1: Tulis test gagal**:
  - `orphan_dev_server_is_agent_leftover`: ppid=Some(1), name "node", own_user, age 300, ports [3000], has_window false → `orphan && agent_leftover && background`.
  - `young_orphan_not_flagged`: sama, age 30 → `!orphan`.
  - `other_user_not_orphan`: own_user false → `!orphan`.
  - `unknown_when_exe_outside_known_dirs`: exe `/Users/x/tmp/a.out` → `unknown`; exe `/Applications/Foo.app/...` atau `/usr/bin/...` → `!unknown`.
  - `kill_gone_pid_is_already_gone`: spawn `sleep 30`/`timeout`, kill lalu wait, panggil `kill_process(pid)` → `AlreadyGone`.
  - `kill_refuses_self`: `kill_process(std::process::id())` → `Refused(_)`.
  - `kill_spawned_child_stops`: spawn `sleep 30` → `Stopped` atau `Killed`, dan child sudah tidak hidup.
- [ ] **Step 2:** `cargo test procs` → FAIL.
- [ ] **Step 3: Implementasi.** `classify`: orphan = own_user && (ppid ∈ {None, Some(1)} || !parent_alive) && age_secs > 120; agent_leftover = orphan || (background && !ports.is_empty() && name ada di daftar dev); dir yang dianggap dikenal: `/Applications`, `/System`, `/usr`, `/bin`, `/sbin`, `/opt/homebrew`, `/Library`, `~/Applications`, `C:\Windows`, `C:\Program Files*`, `/snap`, `/opt`, `~/.cargo/bin`, `~/.local/bin`. `has_window`: macOS `lsappinfo list`/CGWindowList melalui `osascript` dipanggil sekali per 5 detik (cache PID); Windows `EnumWindows` (windows-sys); Linux `wmctrl -lp` bila ada, kalau tidak ada → anggap proses dengan tty sebagai berjendela=false dan tandai `background` hanya bila tidak punya tty. `autostart`: cocokkan exe/nama dengan isi LaunchAgents/LaunchDaemons plist (`ProgramArguments`), Windows `HKCU/HKLM\...\Run` + folder Startup, Linux `~/.config/autostart/*.desktop` + `systemctl --user list-units --type=service --state=running`; disegarkan setiap 30 detik. Sampler memakai sysinfo `refresh_processes` + `refresh_cpu_usage`, mengisi `ports` dari Task 4 dan `gpu` dari Task 4 (sebelum Task 4 selesai, isi kosong/None).
- [ ] **Step 4:** `cargo test procs` → PASS.
- [ ] **Step 5:** Commit `feat: snapshot & klasifikasi proses, kill aman`.

### Task 4: ports & gpu

**Files:** Create `src/ports.rs`, `src/gpu.rs`; Modify `src/procs.rs` (Sampler mengisi `ports`, `gpu`, `gpu_total`)

**Interfaces:**
- Produces:
  - `ports::listening() -> HashMap<u32, Vec<u16>>`
  - `ports::parse_lsof(out: &str)`, `ports::parse_proc_net_tcp(tcp: &str, inode_to_pid: &HashMap<u64,u32>)`, `ports::parse_netstat(out: &str)` → `HashMap<u32, Vec<u16>>` (murni)
  - `gpu::total() -> Option<f32>` (0–100), `gpu::per_process() -> HashMap<u32, f32>` (kosong di macOS)
  - `gpu::parse_ioreg(out: &str) -> Option<f32>` (murni)

- [ ] **Step 1: Tulis test gagal** dengan contoh output yang di-hardcode: `lsof -iTCP -sTCP:LISTEN -nP -FpPn` (pid 123 → port 3000 & 5173), baris `/proc/net/tcp` dengan state `0A` port `0x0BB8`=3000, `netstat -ano` baris `TCP 0.0.0.0:8080 ... LISTENING 4567`, ioreg `"Device Utilization %"=37` → `Some(37.0)`.
- [ ] **Step 2:** `cargo test ports gpu` → FAIL.
- [ ] **Step 3: Implementasi.** gpu: macOS `ioreg -r -d 1 -w 0 -c IOAccelerator` → "Device Utilization %"; Linux `/sys/class/drm/card*/device/gpu_busy_percent`, kalau tidak ada coba NVML; Windows: NVML (fitur `nvidia`), kalau tidak ada → PowerShell `Get-Counter '\GPU Engine(*)\Utilization Percentage'` (pid dari nama instance `pid_1234_`), dipanggil maksimal sekali per 3 detik.
- [ ] **Step 4:** `cargo test` → PASS.
- [ ] **Step 5:** Commit `feat: port listen & penggunaan GPU`.

### Task 5: files (scan file besar + siapa yang membuka)

**Files:** Create `src/files.rs`

**Interfaces:**
- Produces:
  - `struct BigFile { pub path: PathBuf, pub size: u64, pub modified: Option<SystemTime>, pub last_used: Option<SystemTime> }` (last_used = max(mtime, atime))
  - `struct ScanFilter { pub min_bytes: u64, pub older_than_days: Option<u32> }`
  - `struct ScanResult { pub files: Vec<BigFile>, pub skipped: usize }` — urut berdasarkan ukuran, terbesar dulu
  - `fn scan_large(root: &Path, filter: &ScanFilter, cancel: &AtomicBool, progress: &dyn Fn(u64)) -> ScanResult`
  - `const OLD_DEFAULT_DAYS: u32 = 180; const OLD_DEFAULT_MIN_BYTES: u64 = 10 * 1024 * 1024;`
  - `fn openers(paths: &[PathBuf]) -> HashMap<PathBuf, Vec<(u32, String)>>` (pid, nama)
  - `const DEFAULT_MIN_BYTES: u64 = 500 * 1024 * 1024;`

- [ ] **Step 1: Tulis test gagal** (tempdir, file sparse lewat `set_len`):
  - `finds_and_sorts_large`: file 2 MB dan 1 MB, min 1 MB → urut [2MB, 1MB]; file 10 KB tidak ikut.
  - `does_not_follow_symlinks` (unix): symlink ke dir berisi file 2 MB di luar root → tidak terhitung.
  - `skips_unreadable_dirs` (unix): subdir chmod 000 → `skipped >= 1` dan file lain tetap ditemukan (kembalikan izinnya di akhir test).
  - `older_than_filters_recent`: dua file 2 MB, satu dengan mtime & atime diset 200 hari lalu (`File::set_times`) → filter `older_than_days: Some(180)` hanya mengembalikan yang lama.
  - `cancel_stops_early`: cancel=true sejak awal → files kosong.
  - `openers_sees_own_open_file` (unix): buka file dari test → hasil berisi `std::process::id()`.
- [ ] **Step 2:** `cargo test files` → FAIL.
- [ ] **Step 3: Implementasi.** walkdir `follow_links(false)`, `same_file_system(true)`; ukuran dari `symlink_metadata().len()`; panggil `progress` tiap 1000 entri. openers: macOS `lsof -F pc --` untuk paths (batch per 200); Linux pindai `/proc/*/fd` readlink; Windows Restart Manager (`RmStartSession`/`RmRegisterResources`/`RmGetList`).
- [ ] **Step 4:** `cargo test files` → PASS.
- [ ] **Step 5:** Commit `feat: pemindai file besar & deteksi pemakai file`.

### Task 5b: Identifikasi file & duplikat

**Files:** Create `src/identify.rs`, `src/dupes.rs`; Modify `src/files.rs` (`BigFile` bertambah `pub hidden: bool, pub kind: FileKind`)

**Interfaces:**
- Produces:
  - `enum FileKind { Video, Audio, Image, Archive, DiskImage, BuildArtifact, Dependency, Log, Database, Document, Other }` + `fn label(&self) -> &'static str` (bahasa Indonesia)
  - `identify::is_hidden(path: &Path, root: &Path) -> bool` — komponen mana pun di bawah `root` yang diawali `.`; Windows: `FILE_ATTRIBUTE_HIDDEN|SYSTEM`; macOS: `st_flags & UF_HIDDEN`
  - `identify::kind_of(path: &Path) -> FileKind` (murni; path di dalam `target/`, `build/`, `dist/`, `.next/` → BuildArtifact; `node_modules/`, `.venv/`, `venv/`, `Pods/` → Dependency; selain itu dari ekstensi)
  - `struct DupeGroup { pub size: u64, pub hash: String, pub files: Vec<PathBuf> }` (files urut dari mtime terlama)
  - `dupes::find_duplicates(root: &Path, min_bytes: u64, cancel: &AtomicBool, progress: &dyn Fn(u64)) -> Vec<DupeGroup>` (urut berdasarkan ruang yang terbuang, terbesar dulu)
  - `dupes::validate_selection(groups: &[DupeGroup], selected: &HashSet<PathBuf>) -> Result<(), String>` — gagal bila ada grup yang semua salinannya terpilih

- [ ] **Step 1: Tulis test gagal**:
  - `hidden_dotfile_and_dotdir`: `root/.cache/a.bin` dan `root/.x` → hidden; `root/a.bin` → tidak.
  - `kind_by_folder_beats_ext`: `p/target/debug/app` → BuildArtifact; `p/node_modules/x/y.js` → Dependency; `a.mp4` → Video; `a.dmg`/`a.iso` → DiskImage; `a.zip`/`a.tar.gz` → Archive; `a.sqlite` → Database; `a.log` → Log.
  - `finds_identical_not_same_size_different`: tiga file 2 MB (dua identik, satu beda di byte terakhir) → satu grup berisi dua file.
  - `same_prefix_different_tail`: 64 KB pertama sama, sisanya beda → bukan duplikat.
  - `hardlinks_not_reported` (unix): hardlink ke file yang sama → tidak dianggap duplikat (dedup lewat dev+inode).
  - `validate_rejects_all_selected` / `validate_accepts_keep_one`.
- [ ] **Step 2:** `cargo test identify dupes` → FAIL.
- [ ] **Step 3: Implementasi.** Tambah dependensi `blake3`; walk sama seperti `scan_large` (tanpa mengikuti symlink, lewati folder tanpa izin); hash di thread pool (`std::thread::scope`, sebanyak `available_parallelism`).
- [ ] **Step 4:** `cargo test` → PASS.
- [ ] **Step 5:** Commit `feat: identifikasi file tersembunyi/jenis & pencari duplikat`.

### Task 6: apps (daftar aplikasi & sisa)

**Files:** Create `src/apps.rs`

**Interfaces:**
- Consumes: `remove::path_size`, `safety::is_protected_path`
- Produces:
  - `struct InstalledApp { pub name: String, pub id: Option<String>, pub location: PathBuf, pub uninstaller: Option<String>, pub size: u64 }`
  - `fn list_apps() -> Vec<InstalledApp>` (urut nama)
  - `fn leftover_roots() -> Vec<PathBuf>` (per OS)
  - `fn is_leftover_of(app: &InstalledApp, candidate_name: &str) -> bool` (murni)
  - `fn find_leftovers(app: &InstalledApp, roots: &[PathBuf]) -> Vec<PathBuf>` (anak langsung + satu tingkat lebih dalam di tiap root, tanpa path terlindung)
  - `fn app_processes(app: &InstalledApp, procs: &[ProcInfo]) -> Vec<u32>` (exe di dalam `location`)
  - `struct OrphanLeftover { pub path: PathBuf, pub size: u64, pub modified: Option<SystemTime> }`
  - `fn is_system_entry(name: &str) -> bool` (murni)
  - `fn find_orphan_leftovers(apps: &[InstalledApp], roots: &[PathBuf]) -> Vec<OrphanLeftover>` — anak langsung tiap root yang tidak `is_leftover_of` aplikasi mana pun, bukan `is_system_entry`, bukan terlindung, dan namanya bukan perintah yang ada di PATH; urut ukuran terbesar (ukuran diisi pemanggil di latar seperti `size`, fungsi ini isi 0)

- [ ] **Step 1: Tulis test gagal**:
  - `bundle_id_exact`: app id `com.foo.Bar` cocok dengan `com.foo.Bar`, `com.foo.Bar.plist`, `com.foo.Bar.savedState`, `com.foo.Bar.helper`; tidak cocok dengan `com.foo.Barista`.
  - `name_component_exact`: app "Notes" cocok dengan `Notes`, `notes`; tidak cocok dengan `MyNotesApp`, `notes-backup`.
  - `name_with_spaces`: "Visual Studio Code" cocok dengan `Visual Studio Code` dan `visual-studio-code`, `VisualStudioCode`.
  - `orphans_exclude_installed_and_system`: root tempdir berisi `com.foo.Bar/`, `com.apple.Safari/`, `Microsoft/`, `com.gone.OldApp/`, `.DS_Store`, `git/` (git ada di PATH); apps = [Bar] → hanya `com.gone.OldApp`.
  - `system_entries`: `is_system_entry` true untuk `com.apple.x`, `Apple`, `Microsoft`, `CrashReporter`, `.DS_Store`, `.localized`, `fontconfig`, `systemd`, `Packages`, `Temp`; false untuk `com.gone.OldApp`, `Slack`.
  - `find_leftovers_tempdir`: root tempdir berisi `com.foo.Bar/`, `Bar/`, `Other/` → menghasilkan dua yang pertama.
- [ ] **Step 2:** `cargo test apps` → FAIL.
- [ ] **Step 3: Implementasi.** Normalisasi nama: huruf kecil, buang spasi/`-`/`_`/`.`; cocok bila sama dengan nama yang dinormalisasi, atau kandidat == id / diawali `id + "."`. Daftar aplikasi: macOS `/Applications`, `~/Applications` (`*.app`, id dari `Contents/Info.plist` `CFBundleIdentifier` via `plutil -extract CFBundleIdentifier raw`); Windows registry `HKLM/HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall` (DisplayName, InstallLocation, UninstallString) lewat crate `winreg`; Linux `/usr/share/applications`, `~/.local/share/applications` `.desktop` (Name, Exec; id = nama file), plus `flatpak list --app --columns=application` dan `snap list` bila ada. Root sisa: macOS `~/Library/{Application Support,Caches,Preferences,Logs,Saved Application State,Containers,Group Containers,HTTPStorages,WebKit,LaunchAgents}`, `/Library/{Application Support,Caches,LaunchAgents,LaunchDaemons,Preferences}`; Windows `%APPDATA%`, `%LOCALAPPDATA%`, `%PROGRAMDATA%`, `%LOCALAPPDATA%\Programs`; Linux `~/.config`, `~/.local/share`, `~/.cache`, `~/.var/app`. Hitung `size` di thread latar oleh pemanggil (jangan di `list_apps`; isi 0).
- [ ] **Step 4:** `cargo test apps` → PASS.
- [ ] **Step 5:** Commit `feat: daftar aplikasi & pencarian sisa`.

### Task 6b: artifacts (artefak build yang bisa dibuat ulang)

**Files:** Create `src/artifacts.rs`; Modify `src/lib.rs`

**Interfaces:**
- Consumes: `remove::path_size`, `procs::ProcInfo`
- Produces:
  - `enum ArtifactKind { CargoTarget, NodeModules, PythonVenv, PyCache, ToolCache /* .pytest_cache, .mypy_cache, .turbo, .next */, GradleBuild, GlobalCache }` + `fn label(&self) -> &'static str` (Indonesia, mis. "Build Rust (target)")
  - `struct Artifact { pub path: PathBuf, pub kind: ArtifactKind, pub project: PathBuf, pub size: u64, pub last_used: Option<SystemTime>, pub in_use: bool }`
  - `fn classify_dir(dir: &Path) -> Option<ArtifactKind>` (murni terhadap isi FS: cek nama + penanda sibling/isi sesuai spec §4)
  - `fn find_artifacts(root: &Path, cancel: &AtomicBool, progress: &dyn Fn(u64)) -> Vec<Artifact>` — tidak mengikuti symlink, tidak masuk ke artefak yang ditemukan, urut ukuran terbesar
  - `fn global_caches() -> Vec<Artifact>` — hanya yang ada
  - `fn mark_in_use(arts: &mut [Artifact], procs: &[ProcInfo])` — `in_use` bila exe atau cmd proses mengandung path `project`
  - Tambahan varian `ArtifactKind::AgentScratch` ("Scratchpad agent") dan `ArtifactKind::TempTest` ("Sisa test sementara")
  - `fn agent_leftovers_in(tmp_roots: &[PathBuf], now: SystemTime) -> Vec<Artifact>` (bisa dites) dan `fn agent_leftovers() -> Vec<Artifact>` (root: `std::env::temp_dir()`, `/tmp`, `/private/tmp` — dedup setelah canonicalize). Cocokkan: `claude-*/s/*/scratchpad` dan `claude-*/*/tasks` → AgentScratch (project = folder sesi); anak langsung temp bernama `.tmp*`, `tmp*`, `pytest-of-*`, `jest_*`, `cargo-test*`, `codex-*` → TempTest. `last_used` = mtime terbaru di dalam folder (berhenti setelah 10 000 entri); bila `now - last_used < 60 menit` → `in_use = true`. Bukan symlink, bukan terlindung.
  - Test tambahan: `agent_scratch_found_and_recent_is_in_use` (tempdir meniru `claude-501/s/A/scratchpad` lama 2 jam + `claude-501/s/B/scratchpad` baru → keduanya ditemukan, A tidak in_use, B in_use; set mtime dengan `File::set_times`); `temp_test_dirs_matched` (`.tmpAbc`, `pytest-of-rilo`, `random-dir` → hanya dua pertama).

- [ ] **Step 1: Test (tempdir):**
  - `cargo_target_needs_manifest`: `a/target` + `a/Cargo.toml` → CargoTarget; `b/target` tanpa Cargo.toml → None.
  - `node_modules_needs_package_json`, `venv_needs_pyvenv_cfg`, `pycache_always`, `gradle_build_needs_build_gradle`.
  - `does_not_descend_into_artifact`: `a/node_modules/x/node_modules` (+package.json di keduanya) → hanya satu hasil.
  - `size_and_sort`: dua artefak dengan file sparse 3 MB dan 1 MB → urutan terbesar dulu, ukuran benar.
  - `in_use_marks_running_project`: ProcInfo dengan exe `<a>/target/debug/app` → artefak `a/target` in_use; yang lain tidak.
  - `symlink_not_followed`: symlink ke folder berisi artefak → tidak dihitung.
- [ ] **Step 2:** `cargo test artifacts` → FAIL. **Step 3:** implementasi. **Step 4:** PASS + cross check.
- [ ] **Step 5:** Commit `feat: deteksi artefak build`.

### Task 6c: tailscale (kirim file lewat Taildrop)

**Files:** Create `src/tailscale.rs`; Modify `src/lib.rs`

**Interfaces:**
- Consumes: `util::output_of`
- Produces:
  - `fn tailscale_bin() -> Option<PathBuf>` — urutan: PATH, `/usr/local/bin/tailscale`, `/Applications/Tailscale.app/Contents/MacOS/Tailscale`, `C:\Program Files\Tailscale\tailscale.exe`, `/usr/bin/tailscale`
  - `struct Peer { pub name: String, pub dns_name: String, pub os: String, pub online: bool }`
  - `fn parse_status(json: &str) -> anyhow::Result<Vec<Peer>>` (murni; dari `Peer` map: `HostName`, `DNSName` tanpa titik akhir, `OS`, `Online`; diri sendiri dikecualikan; urut online dulu lalu nama)
  - `fn peers() -> anyhow::Result<Vec<Peer>>` (`tailscale status --json`, timeout 5 s)
  - `fn send_file(path: &Path, peer: &Peer, cancel: &AtomicBool) -> anyhow::Result<()>` — argv `file cp -- <path> <dns_name atau name>:`, tanpa shell, tanpa timeout (file besar) tetapi polling `cancel` tiap 200 ms dan kill+wait child bila dibatalkan; error memuat stderr tailscale; tolak folder dengan error "hanya file yang bisa dikirim".
- [ ] **Step 1: Test:** `parse_status_fixture` (fixture JSON dengan Self + 3 peer, satu offline) → 3 peer, self tidak ada, offline di akhir; `send_rejects_directory` (tempdir); `send_cancel_kills_child` memakai fungsi internal `send_with(bin: &Path, ...)` dengan bin = skrip palsu `sleep 30` → kembali Err "dibatalkan" < 2 s. Jangan pernah mengirim file sungguhan dalam test.
- [ ] **Step 2–4:** FAIL → implementasi → PASS + cross check.
- [ ] **Step 5:** Commit `feat: kirim file lewat Tailscale`.

### Task 7: GUI shell + Monitor

**Files:** Create `src/gui/mod.rs`, `src/gui/monitor.rs`; Modify `src/main.rs`, `src/lib.rs`

**Interfaces:**
- Consumes: `procs::{Sampler, Snapshot, kill_process, KillOutcome}`, `util::human_size`
- Produces: `gui::run() -> eframe::Result<()>`; `gui::Confirm { title, lines: Vec<String>, permanent_toggle: bool, on_ok }` — dialog konfirmasi yang dipakai bersama oleh Task 8.

- [ ] **Step 1:** Tema: gelap, latar `#14161c`, panel `#1c1f27`, aksen gradasi teal `#2dd4bf` → ungu `#8b5cf6`, sudut membulat 8 px, font 14 px. Sidebar kiri (180 px) berisi tombol tab ber-ikon: "🧹 Uninstaller", "📦 File Besar", "📊 Monitor"; bawaan membuka Monitor.
- [ ] **Step 2:** Monitor: thread sampler mengirim `Snapshot` tiap 1 detik lewat mpsc; tiga kartu (CPU %, RAM terpakai/total, GPU % atau "—") dengan sparkline 60 titik; chip filter: Semua / Sisa agent / Latar belakang / Auto-start / Tidak dikenal / Yatim; kotak cari; tabel yang bisa diurutkan (Nama, PID, CPU, RAM, GPU, Port, Umur, Label); proses terlindung abu-abu tanpa tombol. Tombol "Hentikan Paksa" per baris + "Hentikan semua yang terfilter" → `Confirm` → `kill_process(p.pid, p.start_time)`, hasilnya ditampilkan sebagai toast (AlreadyGone → "sudah berhenti").
- [ ] **Step 3: Verifikasi:** `cargo build` bersih tanpa warning; jalankan `cargo run`, spawn `python3 -m http.server 8765 &` lalu `disown` dari terminal yang kemudian ditutup → setelah 2 menit muncul di filter "Sisa agent" dengan port 8765; tombol hentikan berhasil. Ambil screenshot.
- [ ] **Step 4:** Commit `feat: GUI shell & tab Monitor`.

### Task 8: Tab Uninstaller & File Besar

**Files:** Create `src/gui/uninstall.rs`, `src/gui/files.rs`; Modify `src/gui/mod.rs`

**Interfaces:**
- Consumes: `apps::*`, `files::*`, `artifacts::*`, `tailscale::*`, `remove::*`, `procs::kill_process`, `gui::Confirm`

- [ ] **Step 1: Uninstaller.** Kiri: daftar aplikasi + cari + ukuran (dihitung bertahap di latar). Kanan: detail aplikasi — lokasi, proses berjalan, checklist sisa (path + ukuran, semua tercentang). Tombol "Hapus Paksa" → `Confirm` (jumlah item, total ukuran, proses yang akan dihentikan, centang "hapus permanen") → kill semua `app_processes` → `remove_paths` (lokasi aplikasi + sisa yang dicentang) → bila ada `failed` karena izin, tawarkan "Coba dengan izin admin" → `remove_paths_elevated`. Di atas daftar aplikasi ada entri khusus **"Sisa Yatim (aplikasi sudah terhapus)"** → panel kanan menampilkan `find_orphan_leftovers` (path, ukuran, terakhir diubah), semuanya **tidak tercentang** secara bawaan, dengan tombol "Hapus terpilih" → `Confirm` → `remove_paths`. Windows: bila `uninstaller` ada, jalankan dulu uninstaller resmi (tunggu sampai selesai), lalu bersihkan sisa. Ringkasan di akhir: dibebaskan X, gagal Y.
- [ ] **Step 2: File Besar.** Pemilih folder (bawaan: home; tombol pintas Downloads, /tmp atau %TEMP%, Development), slider ukuran minimum (100 MB–10 GB, bawaan 500 MB), Scan/Batal + progress jumlah file; tabel (path, ukuran, diubah, "dipakai oleh: node (1234)") dengan checkbox; "Tampilkan di Finder/Explorer"; "Hapus Paksa terpilih" → `Confirm` → kill pemakai file → `remove_paths`. Kolom Jenis + badge "tersembunyi" (ikon 👁‍🗨), chip filter "Hanya tersembunyi" dan per jenis. Sakelar mode di atas: **File Besar | File Lama | Duplikat**. File Lama = `scan_large` dengan `older_than_days` (slider 30–1095 hari, bawaan 180) dan min 10 MB, kolom "terakhir dipakai". Mode Duplikat menampilkan grup yang bisa dibuka-tutup (ukuran × jumlah salinan, "terbuang X"), salinan terlama ditandai "asli" dan tidak tercentang; tombol hapus memanggil `validate_selection` dulu, dan bila gagal tombol nonaktif disertai alasan.
- [ ] **Step 3: Verifikasi:** `cargo build` tanpa warning; buat `~/rilscleaner-test/big.bin` 600 MB dan tahan terbuka (`tail -f big.bin &`) → scan menampilkan file itu dengan "dipakai oleh: tail"; Hapus Paksa menghentikan tail dan memindahkan file ke Trash. Uninstall aplikasi dummy (`/Applications/Dummy.app` + `~/Library/Caches/com.example.dummy`) → keduanya hilang. Ambil screenshot.
- [ ] **Step 3b: Artefak Build & Tailscale.** Sakelar mode tab File Besar menjadi **File Besar | File Lama | Duplikat | Artefak Build | Sisa Agent**. Sisa Agent: `agent_leftovers()` + `mark_in_use`, dikelompokkan per sesi, in_use tidak tercentang, bawaan Permanen. Artefak Build: `find_artifacts` (folder pilihan, bawaan `~/Development` bila ada, else home) + `global_caches()`, dikelompokkan per proyek, `mark_in_use` dengan snapshot proses terakhir; yang in_use tidak tercentang + label "sedang dipakai"; mode hapus bawaan **Permanen** di mode ini (sakelar Trash tetap ada) → `Confirm` → `remove_paths`. Tombol "Kirim ke perangkat…" (mode File Besar/File Lama, file terpilih saja) → dialog daftar `peers()` (offline abu-abu), checkbox "hapus setelah terkirim" (bawaan mati) → thread latar per file dengan progres & Batal; sukses + checkbox → `Confirm` → `remove_paths`. Bila `tailscale_bin()` None → tombol nonaktif dengan tooltip "Tailscale tidak ditemukan".
- [ ] **Step 4:** Commit `feat: tab Uninstaller & File Besar`.

### Task 9: Ikon, installer, README

**Files:** Create `assets/make_icon.py`, `assets/icon.png`, `assets/icon.ico`, `scripts/install-macos.sh`, `scripts/install-linux.sh`, `scripts/install-windows.ps1`, `README.md`; Modify `src/main.rs` (ikon jendela via `include_bytes!("../assets/icon.png")`)

- [ ] **Step 1:** `make_icon.py` (Pillow, pola seperti `rilshub/assets/make_icon.py`): squircle 1024 px dengan gradasi teal→ungu, sapu putih bergaya + tiga kilau; hasilkan icon.png (1024) + icon.ico (16–256).
- [ ] **Step 2:** Installer meniru rilshub: macOS → `cargo install --path .`, bundle `/Applications/RilsCleaner.app` (Info.plist, .icns lewat sips/iconutil, binary disalin), lalu `open -a RilsCleaner`; Linux → `~/.local/share/applications/rilscleaner.desktop` + ikon di `~/.local/share/icons/hicolor/256x256/apps/rilscleaner.png`; Windows → shortcut Start Menu "RilsCleaner" dengan icon.ico. Di Windows, binary memakai `#![windows_subsystem = "windows"]` untuk build release.
- [ ] **Step 3:** README (bahasa Indonesia, gaya rilshub): fitur, tangkapan layar, instalasi per OS, catatan keamanan (Trash bawaan, path/proses terlindung, keterbatasan GPU di macOS).
- [ ] **Step 4: Verifikasi:** `cargo test` semua lulus; `sh scripts/install-macos.sh` → RilsCleaner muncul di Launchpad dengan ikonnya dan bisa dibuka.
- [ ] **Step 5:** Commit `feat: ikon, installer, README`.
