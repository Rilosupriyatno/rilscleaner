# RilsCleaner — Desain

Tanggal: 2026-12-29 · Status: disetujui user

## Maksud dan alasan

Aplikasi pembersih desktop (Rust) untuk macOS, Windows, Linux. Alasan utama: user bekerja dengan
AI agent yang kadang lupa menutup proses (dev server, watcher, test runner) dan meninggalkan sisa
hasil test (folder temp, build artifact, file besar). User ingin satu tempat untuk melihat dan
membersihkan semuanya dengan cepat, termasuk secara paksa.

Sukses = dalam satu jendela user bisa (1) uninstall aplikasi sampai bersih, (2) menemukan dan
menghapus file besar walau sedang dikunci proses, (3) melihat beban RAM/CPU/GPU dan mematikan
proses yang tertinggal, tanpa takut merusak sistem.

## Tujuan

1. **Uninstaller paksa** — daftar aplikasi terpasang + ukuran total termasuk sisa. Detail aplikasi
   menampilkan checklist semua sisa (cache, preferensi, log, support, launch agents/services,
   saved state). "Hapus Paksa": hentikan prosesnya → hapus bundle/instalasi → hapus sisa.
   **Sisa aplikasi yang sudah terhapus** (permintaan user): bagian "Sisa Yatim" di tab Uninstaller —
   entri di folder sisa (Application Support, Caches, Preferences, AppData, ~/.config, dll.) yang
   tidak cocok dengan aplikasi terpasang mana pun dan bukan milik sistem (com.apple.*, Microsoft,
   folder standar OS, folder tool CLI yang masih ada di PATH). Ditampilkan dengan ukuran & terakhir
   diubah, **tidak tercentang secara bawaan** (heuristik bisa salah), bisa dihapus.
2. **File Besar** — pilih folder + batas ukuran (bawaan ≥ 500 MB), hasil urut terbesar. Tiap file
   diberi label bila sedang dibuka proses (nama + PID). "Hapus Paksa": hentikan proses pemakai → hapus.
   **File lama** (permintaan user): mode "File Lama" — file yang tidak dibuka/diubah lebih dari
   N hari (bawaan 180, pakai max(mtime, atime)), ukuran minimum bawaan 10 MB, bisa dihapus.
   **Identifikasi file** (permintaan user): tiap file diberi label **tersembunyi** (nama/folder
   induk diawali titik, atau atribut hidden/system di Windows, atau flag `UF_HIDDEN` di macOS) dan
   **jenis** (video, arsip, image disk, build artifact, log, database, dll. dari ekstensi +
   folder seperti `target/`, `node_modules/`, `.venv/`). Filter: "hanya tersembunyi".
   **File ganda**: mode "Cari Duplikat" di folder terpilih (ukuran minimum bawaan 1 MB) —
   kelompokkan berdasarkan ukuran → hash 64 KB pertama → hash penuh (BLAKE3). Tiap grup menampilkan
   semua salinan; bawaan mencentang semua kecuali yang paling lama (dianggap asli); minimal satu
   salinan per grup wajib tersisa (ditegakkan di inti).
3. **Monitor** — grafik live RAM/CPU/GPU, tabel proses yang bisa diurutkan, "Hentikan Paksa".
   Penanda "tanpa sepengetahuan user" (semua kriteria, sesuai jawaban user):
   - **Latar belakang**: proses tanpa jendela.
   - **Auto-start**: terdaftar jalan saat login/boot (LaunchAgents/Daemons, Run keys/Startup/
     Services, systemd user units/autostart).
   - **Tidak dikenal**: bukan dari lokasi aplikasi/sistem yang wajar.
   - **Yatim (orphan)** *(usulan saya, karena kasus AI agent)*: induknya sudah mati
     (diadopsi PID 1/launchd/init), dari user sendiri, umur > beberapa menit — tipikal dev server
     atau test runner yang ditinggal agent. Juga tampilkan port yang sedang di-listen.
   - Filter cepat "Sisa agent" = yatim ∪ (latar belakang & listen port & proses dev seperti
     node/python/cargo/deno/bun/java).

4. **Artefak Build** (permintaan user, 2026-12-29) — mode di tab File Besar yang mencari folder
   yang bisa dibuat ulang kapan saja: `target/` (ada `Cargo.toml` di sebelahnya), `node_modules/`
   (ada `package.json`), `.venv`/`venv` (berisi `pyvenv.cfg`), `__pycache__`, `.pytest_cache`,
   `.mypy_cache`, `.next`, `.turbo`, `.gradle`, `build/` (ada `build.gradle*`). Ditambah cache
   global: `~/.cargo/registry`, `~/.npm/_cacache`, cache pip, `~/.gradle/caches`. Dikelompokkan per
   proyek: jenis, ukuran, terakhir dipakai. Karena bisa dibuat ulang, bawaan mode ini **hapus
   permanen** (Trash tidak membebaskan ruang) — sakelar Trash tetap ada. Artefak dari proyek yang
   prosesnya sedang berjalan (exe/cwd di dalam proyek) diberi label "sedang dipakai" dan tidak
   tercentang. Pemindai tidak masuk ke dalam artefak yang sudah ditemukan.
4b. **Sisa Agent** (permintaan user, 2026-12-29) — mode di tab File Besar untuk file/folder
   sementara yang ditinggal AI agent setelah test. Bukti di Mac user: `/private/tmp/claude-501/s/*/
   scratchpad` = 7,8 GB dari 60 sesi (satu sesi 3,8 GB). Lokasi yang dipindai: scratchpad Claude
   Code (`<tmp>/claude-<uid>/s/*/scratchpad`), folder sementara Codex/agent lain di `/tmp`,
   `$TMPDIR`/`%TEMP%`, dan folder test sementara umum di temp (`.tmp*` dari crate tempfile,
   `pytest-of-<user>`, `tmp*` buatan mkdtemp, `jest_*`, `cargo-test*`). Ditampilkan per sesi/folder:
   ukuran, terakhir diubah. **Diubah < 60 menit lalu atau ada proses yang membukanya → "sedang
   dipakai", tidak tercentang** (melindungi sesi agent yang sedang berjalan). Bawaan hapus permanen
   (temp; Trash tak membebaskan ruang).
5. **Kirim lewat Tailscale** (permintaan user, 2026-12-29) — di tab File Besar/File Lama, tombol
   "Kirim ke perangkat…" untuk file terpilih (file saja, bukan folder): memakai Taildrop
   (`tailscale file cp -- <file> <perangkat>:`), daftar perangkat dari `tailscale status --json`
   (hanya yang online bisa dipilih). Progres & batal per file. Opsi **"hapus setelah terkirim"**,
   bawaan mati; bila dinyalakan, file baru dihapus (lewat alur hapus biasa) setelah transfer
   sukses. Bila CLI tailscale tidak ditemukan, tombol nonaktif dengan penjelasan.

## Bukan tujuan

- Antivirus/deteksi malware, optimasi registry, "RAM booster", jadwal otomatis, pembersih browser.
- GPU per proses di macOS (tak ada API publik) — Mac hanya total GPU.

## Anti-tujuan (gagal walau jalan)

- Menghapus/mematikan sesuatu yang merusak sistem atau data user tanpa konfirmasi jelas.
- UI yang membingungkan atau aksi paksa tanpa ringkasan apa yang akan hilang.

## Batasan dan pengaman

- Hapus bawaan → **Trash/Recycle Bin**; opsi "hapus permanen" eksplisit.
- Daftar lindung: folder sistem inti (/System, /usr, C:\Windows, /bin, dll.), root home itu sendiri,
  dan proses sistem inti (PID 0/1, kernel_task, WindowServer, launchd, csrss, systemd, explorer, dll.)
  tidak bisa dihapus/dihentikan. RilsCleaner tidak bisa mematikan dirinya sendiri.
- Setiap aksi paksa minta konfirmasi dengan ringkasan (jumlah file, ukuran, proses yang dihentikan).
- Hentikan proses: SIGTERM dulu, tunggu singkat, lalu SIGKILL (Windows: TerminateProcess).
- Butuh hak admin → minta elevasi hanya untuk aksi itu (macOS: osascript "with administrator
  privileges"; Linux: pkexec; Windows: runas). Gagal → pesan jelas, tidak diam.
- Pemindaian berjalan di thread latar; UI tidak membeku; pemindaian bisa dibatalkan.

## Pendekatan yang dipertimbangkan

1. **eframe/egui native (dipilih)** — sama dengan rilshub milik user; satu binary kecil, cepat,
   lintas OS, tanpa webview. Trade-off: tampilan perlu dipoles manual.
2. Tauri + web UI — lebih mudah dibuat cantik, tapi tambah toolchain JS dan webview per OS.
3. Iced/Slint — native juga, tapi beda dari pola proyek user yang sudah ada.

Dipilih (1) karena mengikuti rilshub dan meminimalkan dependensi.

## Keputusan "cara membuat" (keputusan saya, boleh dikoreksi)

- Rust edition 2024, crate `rilscleaner`, binary `rilscleaner`.
- `eframe` (versi seperti rilshub), `sysinfo` (proses/CPU/RAM), `trash` (Recycle/Trash),
  `walkdir`, `dirs`, `anyhow`. GPU: NVML via `nvml-wrapper` opsional di Win/Linux, sisanya baca
  sumber OS (Linux sysfs amdgpu/intel, macOS IOKit `PerformanceStatistics` lewat `ioreg`).
- File terkunci: macOS/Linux via `lsof`/`/proc/*/fd`; Windows via Restart Manager API.
- Port listen: `lsof -iTCP -sTCP:LISTEN` (mac), `/proc/net/tcp` (Linux), `netstat -ano` (Windows).
- Logika inti (deteksi sisa, aturan lindung, klasifikasi proses) di modul murni yang dites unit;
  GUI tipis di atasnya.
- Tampilan: sidebar kiri 3 tab, tema gelap, aksen gradasi teal→ungu; ikon sapu berkilau dibuat
  dengan skrip seperti `rilshub/assets/make_icon.py`.
- Instalasi seperti rilshub: `scripts/install-macos.sh` (bundle .app di /Applications +
  .icns), `install-linux.sh` (.desktop + ikon), `install-windows.ps1` (shortcut Start Menu + .ico).

## Diserahkan ke pembangun

Struktur modul, pola heuristik pencarian sisa per OS, ambang umur proses yatim, detail tata letak.
