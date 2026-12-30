<div align="center">

<img src="assets/icon-256.png" alt="" width="112">

# RilsCleaner

**Bersihkan sisa kerja AI agent dan developer, tanpa menebak apa yang aman dihapus.**

Uninstaller, pencari file besar, dan monitor proses untuk macOS, Windows, dan Linux.<br>
Setiap baris diberi badge **Aman**, **Hati-hati**, atau **Bahaya**, lengkap dengan alasannya.

[![Rilis terbaru](https://img.shields.io/github/v/release/Rilosupriyatno/rilscleaner?label=rilis&color=2ea043)](https://github.com/Rilosupriyatno/rilscleaner/releases/latest)
[![CI](https://github.com/Rilosupriyatno/rilscleaner/actions/workflows/ci.yml/badge.svg)](https://github.com/Rilosupriyatno/rilscleaner/actions/workflows/ci.yml)
[![Unduhan](https://img.shields.io/github/downloads/Rilosupriyatno/rilscleaner/total?label=unduhan)](https://github.com/Rilosupriyatno/rilscleaner/releases)
[![Lisensi: MIT](https://img.shields.io/badge/lisensi-MIT-blue.svg)](LICENSE)

[**Unduh**](#unduh) · [Fitur](#fitur) · [Keamanan](#keamanan) · [Build dari source](#build-dari-source) · [FAQ](#faq)

<img src="docs/screenshots/monitor.png" alt="Tab Monitor: kartu CPU, RAM, GPU, Penyimpanan, dan daftar proses berbadge" width="860">

</div>

## Kenapa RilsCleaner?

AI agent dan alat developer meninggalkan banyak sisa: dev server yang lupa dimatikan, folder
scratchpad berukuran gigabyte, `node_modules` dan `target/` di proyek lama, serta sisa aplikasi
yang sudah dicopot. Pembersih biasa hanya menampilkan daftar file. RilsCleaner juga memberi tahu
**siapa yang memakainya**, **apa akibatnya kalau dihapus**, dan **seberapa aman** menghapusnya.

- 🛡️ **Badge keamanan di setiap baris.** Alasan, akibat, dan pemakainya tampil di tooltip dan di dialog konfirmasi.
- 🤖 **Mengenali sesi Claude Code.** Folder sisa agent diberi judul sesinya dan ditandai masih aktif atau sudah selesai.
- 🗑️ **Masuk Trash dulu.** Penghapusan bisa dibatalkan, kecuali Anda sendiri memilih hapus permanen.
- ⚡ **Ringan dan native.** Satu binary Rust kecil, tanpa Electron, runtime, atau telemetri.

## Unduh

Unduh dari halaman [**Rilis terbaru**](https://github.com/Rilosupriyatno/rilscleaner/releases/latest):

| Sistem | File | Cara pasang |
|---|---|---|
| macOS 11+ (Apple Silicon & Intel) | `RilsCleaner-…-macos-universal.dmg` | Buka `.dmg`, seret **RilsCleaner** ke **Applications** |
| Windows 10/11 (x64) | `RilsCleaner-…-windows-x64.zip` | Ekstrak, jalankan `RilsCleaner.exe` |
| Linux (x64, glibc 2.35+) | `RilsCleaner-…-linux-x64.tar.gz` | Ekstrak, jalankan `./install.sh` |

> [!NOTE]
> Build rilis belum ditandatangani sertifikat developer berbayar, jadi sistem akan memperingatkan
> saat pertama kali dibuka.
> - **macOS:** klik kanan **RilsCleaner** → **Open** → **Open**. Kalau macOS menyebut aplikasinya
>   rusak, jalankan `xattr -dr com.apple.quarantine /Applications/RilsCleaner.app`.
> - **Windows:** di jendela SmartScreen, klik **More info** → **Run anyway**.
>
> Checksum semua file ada di `SHA256SUMS.txt` di halaman rilis.

## Fitur

### Monitor

- Daftar proses dengan RAM, CPU, GPU, port yang didengarkan, proses induk, dan perintahnya.
- Kartu **CPU**, **RAM**, **GPU**, dan **Penyimpanan**, masing-masing dengan grafik riwayat.
- Filter **Aman**, **Sisa agent**, **Yatim**, **Auto-start**, **Latar belakang**, dan **Tidak dikenal**.
- Hentikan per proses, semua yang dicentang, atau semua yang terfilter (maksimal 50). Proses
  diminta berhenti dulu, baru dimatikan paksa kalau tidak merespons.

### Uninstaller

<img src="docs/screenshots/uninstaller.png" alt="Tab Uninstaller: aplikasi beserta sisa file yang akan ikut dihapus" width="760">

- Aplikasi terpasang beserta sisanya: cache, preferensi, log, data pendukung, dan launch
  agent/service.
- **Hapus Paksa** menghentikan aplikasi beserta proses pembantunya, lalu menghapus aplikasi dan
  sisanya.
- **Sisa Yatim** mencari sisa aplikasi yang sudah tidak terpasang.

### File Besar

<img src="docs/screenshots/file-besar.png" alt="Tab File Besar: hasil scan file di atas 500 MB" width="760">

| Mode | Isinya |
|---|---|
| File Besar | File di atas ukuran tertentu (bawaan 500 MB) |
| File Lama | File minimal 10 MB yang lama tidak dibuka atau diubah (bawaan 180 hari) |
| Duplikat | File minimal 1 MB yang isinya sama persis; minimal satu salinan selalu disisakan |
| Artefak Build | `node_modules`, `target/`, `.venv`, cache Gradle, dan hasil build lain yang bisa dibuat ulang |
| Sisa Agent | Scratchpad AI agent dan folder sementara test |

- Ukuran dihitung dari ruang yang benar-benar terpakai di disk, jadi file *sparse* tidak membuat angkanya membengkak.
- File yang sedang dibuka proses diberi label nama dan PID proses itu.
- File terpilih bisa dikirim ke perangkat lain lewat Tailscale (Taildrop).

### Badge keamanan

| Badge | Artinya | Pilih massal |
|---|---|---|
| ✔ **Aman** | Bisa dibuat ulang, salinan kembar, atau ditinggalkan, dan tidak terlihat dipakai | Ikut **Pilih semua yang aman** |
| ⚠ **Hati-hati** | Mungkin data Anda, masih dipakai, atau tidak dikenali | Ikut **Pilih semua kecuali Bahaya** |
| ✖ **Bahaya** | Bagian sistem, atau sesi yang menjalankan RilsCleaner | Tidak pernah bisa dipilih |

Di **Sisa Agent**, folder milik sesi Claude Code diberi judul sesinya dari `~/.claude`:

- **Sesi aktif**: sesinya masih berjalan, badge Hati-hati.
- **Sesi selesai**: badge Aman setelah 1 jam tidak diubah.
- **Sesi tidak dikenali**: badge Aman setelah 24 jam tidak diubah.

## Keamanan

- **Masuk Trash/Recycle Bin dulu.** Hapus permanen hanya dilakukan kalau Anda mencentangnya di dialog konfirmasi.
- **Folder sistem dan folder home dilindungi.** Begitu juga proses inti sistem dan RilsCleaner sendiri.
- **Disk lain tidak ikut terhapus.** Hapus permanen dan hapus sebagai admin menolak folder yang berisi disk lain yang terpasang.
- **Selalu ada konfirmasi.** Setiap penghapusan dan penghentian proses meminta persetujuan dengan ringkasan isinya.
- **Hak admin hanya diminta saat perlu**, dan hanya setelah Anda setuju.
- **Semua tindakan dicatat** di log aktivitas. Buka lewat tombol **Buka log**.

| Sistem | Lokasi log |
|---|---|
| macOS | `~/Library/Logs/RilsCleaner/activity.log` |
| Windows | `%LOCALAPPDATA%\RilsCleaner\activity.log` |
| Linux | `~/.local/state/rilscleaner/activity.log` |

> [!IMPORTANT]
> Badge adalah penilaian otomatis. "Tidak terdeteksi dipakai" belum tentu berarti benar-benar
> tidak dipakai, jadi baca dulu daftarnya sebelum menyetujui.

## Build dari source

Butuh [Rust](https://rustup.rs) stable. Skrip di bawah memasang RilsCleaner atau memperbaruinya
kalau sudah terpasang.

```sh
git clone https://github.com/Rilosupriyatno/rilscleaner.git
cd rilscleaner
```

| Sistem | Perintah | Hasil |
|---|---|---|
| macOS | `sh scripts/install-macos.sh` | `RilsCleaner.app` di `/Applications` |
| Linux | `sh scripts/install-linux.sh` | Binary di `~/.cargo/bin` dan entri di menu aplikasi |
| Windows | `powershell -ExecutionPolicy Bypass -File scripts\install-windows.ps1` | Shortcut di Start menu |

Untuk mencoba tanpa memasang, jalankan `cargo run --release`.

<details>
<summary>Pengembangan</summary>

```sh
cargo test
cargo clippy --all-targets
cargo fmt --check
python3 assets/make_icon.py   # membuat ulang ikon (butuh Pillow)
```

Membuat rilis baru: naikkan `version` di `Cargo.toml`, lalu push tag `vX.Y.Z`. GitHub Actions
akan membangun file `.dmg`, `.zip`, dan `.tar.gz` lalu menerbitkannya sebagai rilis.

</details>

## FAQ

<details>
<summary><b>Kenapa sisa aplikasi di <code>~/Library/Containers</code> tidak terhapus di macOS?</b></summary>

macOS melindungi data aplikasi lain di `~/Library/Containers` dan `~/Library/Group Containers`,
dan kata sandi admin tidak cukup untuk membukanya. Aktifkan RilsCleaner di **Pengaturan Sistem →
Privasi & Keamanan → Full Disk Access**, lalu buka ulang RilsCleaner. Setelah RilsCleaner
diperbarui, izin ini mungkin perlu diberikan lagi.
</details>

<details>
<summary><b>RAM saya terpakai 70%. Apakah itu masalah?</b></summary>

Biasanya tidak. macOS dan sistem lain sengaja memakai RAM kosong sebagai cache. Yang lebih
penting adalah *memory pressure* dan pemakaian swap. RilsCleaner tidak menjanjikan "RAM booster";
yang dihentikan hanya proses yang memang Anda pilih.
</details>

<details>
<summary><b>Kenapa banyak proses berbadge Hati-hati?</b></summary>

Proses yang punya jendela, masih punya proses induk, atau berjalan sebagai layanan sedang
dipakai, jadi menghentikannya bisa membuat pekerjaan yang belum disimpan hilang. Badge Aman
hanya diberikan ke proses yang jelas ditinggalkan, misalnya dev server yatim dari sesi agent
yang sudah selesai.
</details>

<details>
<summary><b>GPU per proses tidak muncul?</b></summary>

Di macOS hanya total pemakaian GPU yang tersedia. Di Windows dan Linux, GPU per proses hanya
terbaca untuk kartu NVIDIA lewat NVML.
</details>

## Batasan

- Pengembangan dan pengujian sehari-hari dilakukan di macOS. Versi Windows dan Linux dibangun
  dan diuji otomatis di CI, tapi baru sedikit dipakai langsung.
- Deteksi "sisa", "yatim", dan "sedang dipakai" bersifat perkiraan.
- RilsCleaner bukan antivirus, pembersih registry, atau "RAM booster".

## Lisensi

[MIT](LICENSE) © Rilo Supriyatno. Perangkat lunak ini diberikan apa adanya, tanpa jaminan apa
pun. RilsCleaner bisa menghapus file dan menghentikan proses, jadi gunakan dengan hati-hati.
