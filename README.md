<p align="center">
  <img src="assets/icon-256.png" alt="RilsCleaner" width="128">
</p>

# RilsCleaner

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="Lisensi: MIT"></a>
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey.svg" alt="Platform: macOS, Windows, Linux">
  <img src="https://img.shields.io/badge/Rust-stable-orange.svg?logo=rust" alt="Rust stable">
</p>

Pembersih desktop untuk macOS, Windows, dan Linux, ditulis dengan Rust. Dibuat terutama untuk
membereskan yang ditinggalkan AI agent: proses yang lupa dimatikan (dev server, watcher, test
runner), folder sementara, hasil build, dan file besar.

## Fitur

### Badge keamanan

Tiap proses dan file diberi badge, dengan alasan, akibat, dan pemakainya di tooltip dan di dialog
konfirmasi:

| Badge | Artinya |
|---|---|
| ✔ Aman | Bisa dibuat ulang, salinan kembar, atau ditinggalkan, dan tidak terlihat dipakai |
| ⚠ Hati-hati | Mungkin data Anda, masih dipakai, atau tidak dikenali RilsCleaner |
| ✖ Bahaya | Bagian sistem atau sesi yang menjalankan RilsCleaner; tidak bisa dipilih |

**Pilih semua yang aman** hanya mencentang baris yang terlihat dan berbadge Aman. **Pilih semua
kecuali Bahaya** ikut mencentang yang Hati-hati; baca alasannya dulu. Bahaya tidak pernah
tercentang. Badge ini penilaian otomatis: "tidak terdeteksi" bukan berarti pasti tidak dipakai.

### Uninstaller

- Daftar aplikasi terpasang beserta sisa-sisanya (cache, preferensi, log, data pendukung,
  launch agent/service), dengan centang per item. Hanya yang berbadge Aman yang tercentang
  secara bawaan.
- **Hapus Paksa**: hentikan prosesnya (termasuk pembantu dan ekstensinya), hapus aplikasinya,
  lalu sisanya.
- **Sisa Yatim**: sisa aplikasi yang sudah tidak terpasang. Ini hasil tebakan, jadi tidak
  tercentang secara bawaan; periksa dulu sebelum menghapus. Berbadge Aman hanya bila pencopotan
  aplikasinya oleh RilsCleaner tercatat di log dalam 90 hari terakhir.

### File Besar

| Mode | Isinya |
|---|---|
| File besar | File di atas ukuran tertentu (bawaan 500 MB) |
| File Lama | File minimal 10 MB yang lama tidak dibuka atau diubah (bawaan 180 hari) |
| Duplikat | File minimal 1 MB yang isinya sama persis; minimal satu salinan selalu disisakan |
| Artefak Build | Hasil build, dependensi, dan cache yang bisa dibuat ulang |
| Sisa Agent | Folder sementara yang ditinggalkan AI agent dan test |

Di Sisa Agent, folder milik sesi Claude Code diberi judul sesinya dari `~/.claude`: **Sesi aktif**
(masih berjalan, Hati-hati), **Sesi selesai** (Aman setelah 1 jam diam), atau **Sesi tidak
dikenali** (Aman setelah 24 jam diam). Folder `s/<angka>` yang namanya tanpa ID sesi dicocokkan
dari waktu dibuatnya dengan waktu mulai sesi dan transkripnya.

File yang sedang dibuka proses diberi label nama dan PID-nya. File terpilih juga bisa dikirim ke
perangkat lain lewat Tailscale (Taildrop), bila Tailscale terpasang.

### Monitor

- Proses beserta RAM, CPU, GPU, port yang didengarkan, induk, dan perintahnya.
- Kartu CPU, RAM, GPU, dan **Penyimpanan** (terpakai dan tersedia di disk folder home), masing-masing dengan grafik riwayat.
- Filter **Aman**, **Sisa agent**, **Yatim**, **Auto-start**, **Latar belakang**, dan **Tidak dikenal**.
- **Hentikan** paksa per proses, yang dicentang, atau semua yang terfilter (maksimal 50). Proses diminta berhenti dulu, baru
  dimatikan paksa.

## Tangkapan layar

Diambil dari aplikasi yang berjalan di macOS, dengan folder rumah berisi data contoh.

![Tab Monitor: grafik CPU, RAM, GPU dan daftar proses](docs/screenshots/monitor.png)

![Tab Uninstaller: aplikasi contoh beserta sisa file yang akan ikut dihapus](docs/screenshots/uninstaller.png)

![Tab File Besar: hasil scan file di atas 500 MB](docs/screenshots/file-besar.png)

## Pemasangan

Butuh [Rust](https://rustup.rs). Jalankan dari folder proyek; jalankan lagi untuk memperbarui.
Di Windows, **tutup RilsCleaner dulu sebelum memperbarui**, karena `.exe` yang sedang berjalan
terkunci.

| OS | Perintah | Hasil |
|---|---|---|
| macOS | `sh scripts/install-macos.sh` | `RilsCleaner.app` di `/Applications` (muncul di Launchpad) |
| Linux | `sh scripts/install-linux.sh` | Binary di `~/.cargo/bin` dan entri di menu aplikasi |
| Windows | `powershell -ExecutionPolicy Bypass -File scripts\install-windows.ps1` | Shortcut "RilsCleaner" di Start menu |

Di macOS, `APP_DIR=~/Applications sh scripts/install-macos.sh` memasang di folder lain tanpa
membuka aplikasinya. Untuk mencoba tanpa memasang: `cargo run --release`.

Di Linux, GPU NVIDIA dibaca lewat NVML (fitur `nvidia`, sudah diaktifkan oleh skrip). Pustakanya
dimuat saat aplikasi berjalan, jadi pemasangan tetap berhasil di komputer tanpa NVIDIA.

## Pengaman

- Penghapusan masuk **Trash / Recycle Bin**, kecuali Anda mencentang **Hapus permanen** di dialog
  konfirmasi. Ruang baru kembali setelah Trash dikosongkan atau bila dihapus permanen.
- Hapus permanen dan hapus sebagai admin menolak folder yang berisi disk lain yang terpasang.
- Folder sistem, folder home, dan proses inti sistem tidak bisa dihapus atau dihentikan.
  RilsCleaner juga tidak bisa mematikan dirinya sendiri.
- Setiap penghapusan dan penghentian minta konfirmasi dengan ringkasan isinya.
- Hak admin hanya diminta saat dibutuhkan, dan hanya setelah Anda menyetujuinya.
- Setiap penghapusan dan penghentian dicatat; buka lewat tombol **Buka log**. Letaknya
  `~/Library/Logs/RilsCleaner/activity.log` (macOS), `%LOCALAPPDATA%\RilsCleaner\activity.log`
  (Windows), atau `~/.local/state/rilscleaner/activity.log` (Linux).

## Full Disk Access (macOS)

macOS melindungi data aplikasi lain di `~/Library/Containers` dan `~/Library/Group Containers`;
kata sandi admin tidak membantu. Agar sisa itu ikut terhapus, aktifkan RilsCleaner di **Pengaturan
Sistem → Privasi & Keamanan → Full Disk Access**, lalu buka ulang RilsCleaner. Setelah memasang
ulang atau memperbarui RilsCleaner, izin ini mungkin perlu diberikan lagi.

## Batasan

- Pengembangan dan pengujian dilakukan di macOS. Kode Linux dan Windows lolos pemeriksaan
  kompilasi silang, tetapi **belum pernah dijalankan** di kedua OS itu.
- GPU per proses tidak tersedia di macOS (hanya total). Di Linux hanya untuk NVIDIA.
- Deteksi "sisa", "yatim", dan "sedang dipakai" bersifat perkiraan. Baca daftarnya sebelum
  menyetujui.
- Bukan antivirus, pembersih registry, atau "RAM booster".

## Pengembangan

```sh
cargo test
cargo clippy --all-targets
cargo fmt --check
python3 assets/make_icon.py   # membuat ulang ikon (butuh Pillow)
```

## Lisensi

Dirilis di bawah [Lisensi MIT](LICENSE). Boleh dipakai, diubah, dan dibagikan, termasuk untuk
keperluan komersial, asalkan pemberitahuan hak cipta dan lisensinya tetap disertakan. Perangkat
lunak ini diberikan apa adanya, tanpa jaminan apa pun. Gunakan dengan hati-hati, karena aplikasi
ini bisa menghapus file dan menghentikan proses.
