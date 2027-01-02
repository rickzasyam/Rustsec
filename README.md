<p align="center">
  <img src="assets/rustsec-logo.svg" width="128" alt="Rustsec Logo" />
</p>

# Rustsec

Your own Windows PC from anywhere, for work and for games: one small program, no VPN, no server to run. The app speaks English; this guide is in Indonesian.

Rustsec menampilkan PC rumah di laptop lewat internet, seolah-olah Anda duduk di depannya.

- **Setajam aslinya.** Bagian layar yang diam dikirim persis, titik demi titik. Yang bergerak dikirim sebagai video.
- **Cepat.** Di luar perjalanan di internet, kedua komputer hanya butuh beberapa milidetik untuk setiap gambar.
- **Tanpa VPN, tanpa mengatur router, tanpa mendaftar.** Cukup nama dan kata sandi yang sama di kedua komputer.
- **Lengkap.** Suara, salin-tempel teks dan gambar dua arah, gamepad dengan getaran, beberapa monitor, dan ukuran layar PC yang mengikuti laptop.

Cara kerjanya, dengan angka hasil ukur, ada di [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Memasang

Di PC rumah **dan** di laptop:

1. Unduh [`rustsec.exe`](https://github.com/rickzasyam/Rustsec/releases/tag/windows-latest), simpan di folder tetap, lalu buka. Kalau muncul "Windows protected your PC", klik **More info**, lalu **Run anyway**. Kalau Windows bertanya soal jaringan, klik **Allow**.
2. Karang satu nama dan satu kata sandi, ketik sama persis di kedua komputer, lalu klik **Sign in**. Kata sandi minimal 10 karakter. Paling baik empat kata acak, karena siapa pun yang bisa menebaknya bisa memakai PC Anda.
3. Cocokkan **Login code** di **Settings**, **Account**. Isinya harus sama di kedua komputer. Kalau beda, ada yang salah ketik.

Di PC rumah saja, cukup sekali:

4. Buka **Settings**, pilih **Host**, lalu ubah **Run when my computer starts** menjadi **On**.
5. Atur Windows supaya PC tidak tidur. Jendela Rustsec boleh dikecilkan (**Minimize**), tetapi jangan ditutup.

Di laptop, klik **Connect** pada nama PC rumah.

Untuk memakai gamepad, pasang juga driver [ViGEmBus](https://github.com/nefarius/ViGEmBus/releases) di PC rumah.

## Memakai

| Pintasan | Gunanya |
|---|---|
| Ctrl+Shift+M | Membuka menu, sama seperti tombol logo di kiri atas |
| Ctrl+Shift+W | Layar penuh atau jendela |
| Ctrl+Shift+I | Alt+Tab dan tombol Windows dikirim ke PC, atau tetap di laptop |
| Ctrl+Shift+D | Monitor berikutnya |
| Ctrl+Alt+` | Memutuskan sambungan |

Setelan berikut ada di menu saat tersambung, dan di **Settings** bagian **Client**:

| Setelan | Bawaannya | Kapan diubah |
|---|---|---|
| Bandwidth limit | 30 Mbps | Naikkan kalau internet kencang dan game kurang tajam saat bergerak. Jalur yang lambat dikenali sendiri. |
| Resolution | Same as this screen | Sebaiknya dibiarkan: hanya dengan ini setiap titik tampil persis. Setelah selesai, PC kembali ke ukurannya sendiri. |
| Constant FPS | Mati | Nyalakan kalau game harus tetap lancar di internet lambat, walaupun kurang tajam. Di **Settings** pilihannya ada di **When the line is slow**. |
| Lock bitrate | Mati | Selalu memakai seluruh Bandwidth limit. Hanya untuk jalur yang pasti kuat. |
| Codec | Automatic | Pilih H.264 kalau gambar di laptop lama tersendat. |

## Membaca angkanya

Nyalakan **Stats** di menu. Contohnya:

`Direct over the internet | Network 18 ms | Delay 27 ms (max 35) | 60 fps | 22.4 Mbps | H.265`

- **Direct over the internet** atau **Same network** berarti jalurnya langsung. **Over a relay** berarti lewat perantara gratis, yang hanya melewatkan sekitar 0,35 Mbps: cukup untuk klik dan membaca, tidak untuk game.
- **Network** adalah waktu pergi-pulang di internet. Tidak ada program yang bisa mempercepatnya.
- **Delay** adalah waktu dari gambar muncul di layar PC sampai tampil di laptop. Separuh Network sudah termasuk; sisanya kerja kedua komputer.
- **fps** hanya menghitung gambar baru. Layar yang diam tidak mengirim apa-apa, jadi angka kecil di situ wajar.

## Kalau ada masalah

| Gejala | Yang dicoba |
|---|---|
| PC rumah tidak ada di daftar | Cocokkan Login code, pastikan Rustsec di sana terbuka dan **Hosting** menyala (**Settings**, **Host**), lalu klik **Reload**. |
| "... does not answer" | PC mati atau tidur, atau Rustsec di sana tertutup. |
| "The PC cannot show its screen ..." | Layar PC terkunci, atau Windows di sana sedang meminta izin. Harus dibuka langsung di PC. |
| "Windows ignores your clicks ..." | Yang Anda klik jendela milik administrator, misalnya Task Manager, dan Windows melindunginya dari program biasa. Klik di tempat lain (jendela lain, taskbar, atau desktop) untuk melanjutkan, atau tekan tombol Windows kalau jendela itu memenuhi layar. Supaya jendela itu sendiri bisa dipakai, nyalakan **Control administrator windows** di Rustsec pada PC (**Settings**, **Host**). |
| Tertulis "Over a relay" | Salah satu jaringan menolak jalur langsung. Coba hotspot HP, nyalakan UPnP di router rumah, atau teruskan port UDP 47960 ke PC. |
| Tersendat, angka Network naik-turun | Wi-Fi atau internetnya. Dekati router, pakai Wi-Fi 5 GHz, atau pakai kabel. |
| Tersendat, angka Network tenang | Turunkan Bandwidth limit atau resolusinya. Periksa juga apakah kartu grafis PC sedang penuh oleh pekerjaan lain, misalnya render. |
| Game tidak mengenali gamepad | Pasang ViGEmBus di PC rumah. |
| Yang lain | **Settings**, **Account**, **Open log** memperlihatkan apa yang terjadi. |

## Batasannya

- Layar terkunci dan jendela izin Windows (UAC) tidak bisa ditampilkan.
- Jendela milik administrator (Task Manager, banyak pemasang program) tidak bisa dipakai dari jauh: Windows mengabaikan klik dan ketikan untuknya dari program biasa. **Control administrator windows** menjalankan Rustsec sebagai administrator supaya itu tidak terjadi. Di PC yang Windows-nya selalu meminta izin, seseorang harus menjawabnya setiap kali Rustsec dibuka.
- Setelah PC dinyalakan ulang, seseorang harus masuk ke Windows dulu sebelum Rustsec berjalan.
- Monitor PC yang dimatikan lewat tombolnya bisa hilang dari Windows, dan tanpa monitor tidak ada gambar. Biarkan menyala, atau atur Windows supaya mematikannya sendiri: yang itu bisa dibangunkan lagi oleh Rustsec.
- Selama ada yang tersambung, program yang memenuhi prosesor PC mengalah satu tingkat (di Task Manager: Below normal), supaya gambarnya tidak terlambat. Setelah itu prioritasnya dikembalikan.
- Hanya satu perangkat yang menonton pada satu waktu, dan hanya gamepad pertama yang diteruskan.
- Versi 0.3 dan sesudahnya tidak bisa tersambung dengan versi 0.2. Perbarui semua perangkat.

## Keamanan

- Semua data terenkripsi dari satu komputer Anda ke komputer Anda yang lain. Perantara di tengah tidak bisa membacanya.
- Tidak ada server akun. Nama dan kata sandi diubah menjadi kunci di komputer Anda sendiri, dan yang disimpan hanya hasilnya, terkunci oleh Windows.
- Karena itu kata sandi adalah satu-satunya kunci. Jangan pakai kata sandi yang sudah dipakai di tempat lain.
- **Control administrator windows** mati dari awal. Kalau dinyalakan, siapa pun yang tahu login Anda bisa mengubah apa saja di PC itu, juga Windows-nya.
- Laptop hilang? Di PC rumah klik **Sign out**, lalu masuk lagi dengan kata sandi baru. Laptop yang hilang tidak bisa masuk lagi.
- Server umum milik [n0](https://www.iroh.computer) memperkenalkan kedua komputer, dan meneruskan data yang tetap terenkripsi kalau jalur langsung tidak ada. n0 bisa melihat alamat internet Anda, tetapi tidak isinya. Layanannya gratis dan tanpa jaminan.
- Pembaruan diambil dari halaman GitHub ini. Siapa pun yang menguasai akun GitHub-nya menguasai pembaruannya, jadi lindungi akun itu dengan verifikasi dua langkah.

## Android

[`rustsec-android.apk`](https://github.com/rickzasyam/Rustsec/releases/tag/android-latest) menampilkan PC di HP, dengan perbesaran dua jari dan gamepad. Setiap versi baru dicoba dulu di HP emulator sebelum terbit (`android/try_app.py`): memperbarui, masuk, menyambung, melihat, mengetuk, dan mengetik. Salin-tempel belum ada, dan game yang menahan mouse belum bisa dikendalikan dengan sentuhan.

## Untuk pengembang

```powershell
cargo build --release -p rustsec-app   # hasilnya target\release\rustsec.exe
cargo test -p rustsec-protocol -p rustsec-capture -p rustsec-app -p rustsec-android-ffi
cargo test -p rustsec-net              # sendirian, karena mengukur waktu sungguhan
```

Percobaan di layar sungguhan hanya berjalan kalau diminta, satu per satu, saat PC tidak dipakai, karena mouse dan keyboard bergerak sendiri. Semuanya ada di `crates/rustsec-app/src/bench.rs`:

```powershell
cargo test -p rustsec-app this_pc_in_use -- --ignored --nocapture                  # layar berganti ukuran dan kembali
cargo test -p rustsec-app the_window_in_use -- --ignored --nocapture               # setiap titik, mouse, keyboard
cargo test --release -p rustsec-app the_way_to_the_eyes -- --ignored --nocapture   # jeda sampai cahaya di monitor
```

Menerbitkan versi baru: naikkan `CURRENT_VERSION_CODE` dan `CURRENT_VERSION_NAME` di `crates/rustsec-app/src/updater.rs`, untuk HP `versionCode` dan `versionName` di `android/app/build.gradle.kts`, lalu push ke `main`. GitHub membangun dan menerbitkannya, dan semua Rustsec yang terpasang menawarkannya lewat tombol **Update**.
