# Cara kerja Rustsec

Tulisan ini menjelaskan bagaimana dua komputer yang berjauhan bisa tersambung dengan jeda sangat kecil, dan kenapa Rustsec dibuat seperti ini. Semua angkanya hasil mengukur program ini sendiri; keadaannya ditulis di [bagian 9](#9-angka-hasil-ukur).

## 1. Dari mana datangnya jeda

Anda menekan satu tombol di laptop dan menunggu hurufnya muncul. Di antaranya ada sederet loket, dan waktu tunggu di semua loket dijumlahkan.

| Loket | Cara Rustsec memendekkannya |
|---|---|
| Tombol berjalan ke PC rumah | Langsung dikirim, dan selalu didahulukan dari yang lain |
| PC menggambar hasilnya | Saat ukuran layar diganti, dipilih kecepatan monitor yang tertinggi dan seirama dengan layar laptop |
| Mengambil gambar layar dan mencari yang berubah | Gambarnya tidak pernah keluar dari kartu grafis |
| Memadatkannya menjadi video | Setelan tercepat, dan kartu grafis dijaga tetap bangun |
| Gambar berjalan ke laptop | Tidak boleh ada antrean di jalan |
| Membuka videonya | Dikerjakan kartu grafis laptop |
| Menampilkannya | Setiap gambar mendapat gilirannya sendiri di layar, dan tidak pernah lebih dari satu yang menunggu |

Dari gambar muncul di layar PC, semua loket di dalam kedua komputer bersama-sama butuh 4 ms. Sampai benar-benar menjadi cahaya di monitor, 8,4 ms. Sisanya adalah perjalanan di internet: kalau Network 20 ms, yang terasa kira-kira 30 ms, ditambah waktu PC menggambar.

Itulah inti program seperti ini. Perjalanannya sendiri tidak bisa dipercepat, jadi semua usaha dipakai supaya tidak ada tambahan apa pun.

## 2. Menemukan PC rumah tanpa server sendiri

Alamat internet PC rumah bisa berubah kapan saja. Aplikasi lain menyelesaikannya dengan server akun milik perusahaan. Rustsec memakai papan pengumuman umum dan amplop tersegel.

1. Dari nama dan kata sandi dihitung beberapa kunci. Hitungannya selalu sama, jadi laptop dan PC mendapat kunci yang sama tanpa pernah bertukar kabar. Hitungan itu sengaja dibuat berat, sekitar 0,1 detik dan 64 MB memori, supaya menebak jutaan kata sandi menjadi mahal.
2. PC rumah menempelkan catatan di papan umum milik n0: "saya ada, begini cara menghubungi saya". Catatan itu ditaruh di bawah nama acak yang hanya bisa dihitung oleh orang yang tahu loginnya. Nama PC di dalamnya disegel.
3. Laptop menghitung nama acak yang sama, membaca catatannya, dan tahu harus ke mana.

Di dalam satu rumah papan itu tidak dibutuhkan. PC memanggil di jaringan lokal setiap 1,5 detik (UDP 47950), juga dalam amplop tersegel.

Kode: `account.rs`, `directory.rs`, `lan.rs`, `find.rs`.

## 3. Menembus dua router tanpa VPN

Router di rumah itu seperti satpam. Surat keluar selalu boleh lewat. Surat masuk ditolak, kecuali balasan untuk surat yang baru saja keluar. Di kedua ujung ada satpam seperti itu, jadi tidak ada yang bisa memulai.

Triknya bernama *hole punching*. Kedua komputer berkenalan dulu lewat perantara, lalu saling mengirim surat pada saat yang sama. Setiap satpam melihat surat keluar lebih dulu, sehingga surat yang masuk dikira balasannya. Sejak itu jalur langsung terbuka, dan perantaranya tidak dipakai lagi.

- Kalau satpamnya terlalu ketat, data tetap lewat perantara (*relay*). Perantara hanya meneruskan amplop tertutup dan tidak bisa membukanya. Selalu bisa, tetapi memutar (dari rumah ini 34 ms pergi-pulang lewat Singapura) dan sempit: perantara gratis ini hanya melewatkan sekitar 0,35 Mbps (diukur 25 Desember 2026).
- Sambungannya punya nomor sendiri, tidak terikat pada alamat. Kalau laptop pindah dari Wi-Fi ke hotspot HP, sambungan yang sama berjalan terus.
- Kalau semuanya putus, laptop mencoba terus sampai PC menjawab lagi.

Semua ini dikerjakan oleh pustaka [iroh](https://www.iroh.computer), di atas QUIC. QUIC adalah standar internet modern yang juga dipakai browser, dan terenkripsi sejak paket pertama.

Kode: `link.rs`, `visit.rs`.

## 4. Satu jalan dengan beberapa lajur

Kalau semua kiriman antre di satu lajur, satu gambar besar menahan semua ketikan di belakangnya. Karena itu kirimannya dipisah, dan lajur yang satu tidak pernah menunggu lajur yang lain.

| Lajur | Isinya | Urutan |
|---|---|---|
| Control | Tombol, klik, bentuk pointer | Paling dulu |
| Video | Gambar yang bergerak, dan ketikan yang baru muncul | Kedua |
| Clipboard | Salin-tempel | Ketiga |
| Tiles | Potongan persis untuk bagian yang sudah diam | Terakhir |

Di samping itu ada kartu pos: paling cepat, tetapi boleh hilang. Isinya gerakan mouse, suara, dan tanda terima gambar. Kartu pos gerakan mouse selalu menulis jumlah gerakan sejak awal, bukan hanya yang terakhir. Kalau satu hilang, kartu berikutnya sudah membawa semuanya.

Kode: `wire.rs`.

## 5. Jangan pernah ada antrean

Inilah bagian terpenting untuk jarak jauh.

Setiap router punya gudang. Kalau PC mengirim lebih cepat daripada kemampuan internet, kelebihannya tidak ditolak, melainkan ditumpuk di gudang. Gambarnya tetap lengkap, tetapi makin lama makin terlambat. Itulah rasa berat yang sering muncul saat remote.

Rustsec mencegahnya begini:

1. Laptop mengirim tanda terima untuk setiap gambar, jadi PC tahu berapa lama perjalanannya. Perjalanan tersingkat dalam sepuluh detik terakhir dianggap sebagai jalan yang kosong.
2. Kalau gambar-gambar terus terlambat lebih dari 15 ms dari itu, ada dua kemungkinan: gudangnya mulai terisi, atau jalannya sendiri menjadi lebih panjang, seperti yang sering terjadi di Wi-Fi. PC berhenti mengirim sebentar, sampai gudang itu pasti kosong, lalu melihat gambar berikutnya. Kalau yang itu cepat lagi, memang gudangnya: kecepatan diturunkan sedikit di bawah yang benar-benar sampai, lalu dinaikkan lagi pelan-pelan. Kalau sama lambatnya, jalannya yang lebih panjang, dan kecepatan tidak diubah. Gambar kecil tidak ikut dihitung: saat layar hampir diam, bukan ukuran gambar yang membuatnya terlambat. Kalau gambar besar tiba jauh lebih cepat daripada perkiraan, kecepatan naik separuhnya setiap kali, jadi dalam dua detik sudah pulih.
3. Radio Wi-Fi di HP sering tidur sebentar untuk menghemat baterai. Gambar yang datang saat itu menunggu di router, kadang setengah detik, padahal jalurnya lebar. Karena itu PC mengukur dua hal secara terpisah: seberapa terlambat paket pertama sebuah gambar (karena antrean, atau karena radionya tidur), dan berapa lama dari paket pertama sampai paket terakhir (lebar jalurnya). Kalau yang kedua jauh lebih singkat daripada perkiraan, jalurnya memang lebar, dan gambar boleh terlambat sampai 50 ms tanpa mengubah kecepatan. Gambar pertama langsung menunjukkan lebar jalur itu: PC mulai di 85 % darinya, dan di dekat batas itu hanya naik pelan-pelan. Lebar jalur yang penuh pun hanya diukur selama jalurnya sibuk, supaya saat-saat sepi sebelumnya tidak membuatnya tampak sempit. Sejak versi 0.3.5 aplikasi HP juga meminta Android agar radio itu tetap bangun selama gambar mengalir.
4. Kalau gambar sebelumnya belum sampai pada waktunya, gambar berikutnya dilewati. Yang sesudahnya lebih segar. Jadi jalur yang penuh tidak pernah menambah jeda. Ada kelonggaran 70 ms, karena Wi-Fi sering diam sebentar lalu mengantar semuanya sekaligus. Melewatkan gambar di saat itu hanya membuat gerakan patah.
5. Kalau jalurnya lambat, gambar yang bergerak dibuat lebih kecil dulu, sampai batas yang masih enak dilihat (untuk 1080p60 sekitar 6 Mbps). Baru di bawah batas itu jumlah gambarnya yang dikurangi, kecuali **Constant FPS** menyala.
6. Satu paket yang hilang bukan alasan untuk melambat. Cara biasa di internet dibuat untuk mengunduh file, dan ia mengerem setiap kali ada yang hilang. Di Wi-Fi yang kehilangan 3 % paket, itu berarti jeda setengah detik.
7. Laptop dan HP hanya mengirim sedikit: gerakan mouse, tombol, dan tanda terima. Di sana cara biasa (CUBIC) justru yang paling cepat. Sampai versi 0.3.1 dipakai cara lain (BBR), yang menebak kemampuan jalur dari banyaknya kiriman. Kirimannya sedikit, maka tebakannya kecil, lalu mouse dan tanda terima harus antre di laptop sendiri. PC menerima tanda terima yang terlambat itu dan mengira jalurnya penuh.
8. Prosesor PC yang penuh juga membuat antrean. Windows menyerahkan setiap paket kepada bagian yang prioritasnya biasa saja, dan di belakang render yang memakai seluruh prosesor, paket itu menunggu 15 sampai 100 ms. Karena itu, selama ada yang tersambung, Rustsec membuat program yang paling memenuhi prosesor mengalah satu tingkat (di Task Manager: Below normal). Program itu tetap memakai semua yang tersisa, dan mendapat prioritasnya kembali begitu ia tenang atau yang menonton pergi.
9. Alat yang lambat membuka video juga punya antrean. Tanda terima menyebut gambar mana yang sudah tampil, dan kalau lebih dari dua masih menunggu dibuka, PC menunggu. Ada alat yang selalu menahan beberapa gambar, dan baru mengeluarkannya kalau yang berikutnya masuk. PC mengenalinya begini: semua kiriman sudah sampai, tetapi 0,2 detik tidak ada yang tampil. Sebanyak itulah yang ditahannya, dan sebanyak itu tidak dihitung sebagai antrean. Sampai versi 0.3.1, PC dan alat seperti itu saling menunggu selamanya: di HP hanya gambar pertama yang tampil, padahal kliknya sampai. Sekarang tiga hal mencegahnya. PC tidak pernah berhenti untuk selamanya, juga kalau tanda terimanya tidak pernah datang. HP menghitung sendiri urutan gambarnya kalau pembuka videonya mengembalikan nomor yang salah. Dan kalau pembuka H.265 di HP macet selama tiga detik, HP meminta H.264. Semua itu ditulisnya juga ke `rustsec.log` di PC.

Kode: `pace.rs` untuk kecepatan gambar, `link.rs` untuk sisi laptop, `room.rs` untuk prosesor yang penuh. Untuk mencobanya sendiri, `line_in_a_box.rs` membuat jalur internet tiruan di dalam tes. Ubah angka di `pictures_stay_fresh_on_good_and_bad_lines` (`visit.rs`), lalu lihat apa yang terjadi:

```powershell
cargo test -p rustsec-net pictures_stay_fresh -- --nocapture
```

## 6. Dua cara mengirim gambar

Layar 2560x1440 yang dikirim apa adanya, 60 kali per detik, butuh 7.000 Mbps. Video memadatkannya menjadi sekitar 30 Mbps, tetapi membuang detail kecil, dan itu terlihat pada huruf. Rustsec memakai keduanya.

- Layar dibagi menjadi kotak 64x64 titik. Kartu grafis membandingkan gambar baru dengan gambar sebelumnya dan mencatat kotak yang berubah.
- **Yang bergerak** (film, game, jendela yang diseret) dikirim sebagai video. Selama bergerak, mata tidak melihat detail kecil yang hilang.
- **Yang sudah diam 120 ms** dikirim ulang persis, dipadatkan tanpa membuang apa pun. Karena itu teks yang diam sama persis dengan aslinya.
- **Yang berubah sebentar** (ketikan, menu) langsung dikirim persis, tanpa sempat kabur dulu.
- **Yang bergerak bersama dikirim bersama.** Kotak yang menempel pada bagian bergerak ikut lewat video. Tanpa aturan ini tepi sebuah jendela bisa tiba lebih dulu daripada isinya.

Lajur bisa saling menyalip, jadi kedua komputer memegang buku yang sama: kotak mana berasal dari gambar yang mana. Potongan yang sudah basi dibuang.

Kode: `scene.rs`, `tiles.rs`, `canvas.rs`; pekerjaan di PC diatur `feed.rs`, di laptop `painter.rs`.

## 7. Kartu grafis yang tetap bangun

Kartu grafis NVIDIA tertidur di sela pekerjaan kecil, dan setiap kali bangun ia lamban. Untuk remote itu terus terjadi: satu gambar, lalu diam 16 ms. Rustsec memintanya tetap siaga, dengan cara yang sama seperti game yang memakai Reflex. Jeda di kedua komputer turun dari 15 menjadi 6 ms. Harganya sekitar 35 sampai 40 watt, hanya selama ada yang tersambung.

Pengode videonya memakai setelan tercepat. Setelan yang lebih teliti menambah 1 sampai 3 ms per gambar, sedangkan bedanya paling banyak 0,2 dB, dan itu tidak terlihat. Kalau pengodenya tidak menjawab selama 3 detik, misalnya karena driver dimulai ulang, ia dilepas dan dibuka lagi.

Kalau seluruh layar tiba-tiba berganti, satu gambar bisa 7 sampai 20 kali lebih besar daripada biasanya, dan semua gambar di belakangnya ikut menunggu. Karena itu pengode hanya boleh menabung 1/30 detik. Waktu masih 1/6 detik, gambar seperti itu butuh setengah detik di jalur yang turun ke 8 Mbps; sekarang 0,15 detik.

Kode: `gpu.rs`, `hw_encoder.rs`.

## 8. Yang terjadi di laptop

- Pointer mouse digambar oleh laptop sendiri, jadi mengikuti tangan tanpa jeda sama sekali. PC hanya mengirim bentuknya.
- Kalau game di PC menyembunyikan dan menahan pointer, laptop berganti mengirim gerakan, bukan posisi.
- Tombol dikirim sesuai urutan ditekan. Kalau sambungan mati, PC melepas semua tombol, supaya tidak ada yang tersangkut.
- Jendela layar penuh ditampilkan langsung oleh monitor, tanpa lewat penyusun gambar Windows. Ada tiga kanvas: satu tampil, satu menunggu, satu dilukis.

Kode: `viewer.rs`, `client.rs`, `input.rs`, `menu.rs`.

### Irama: kenapa 60 gambar per detik bisa tetap patah-patah

Layar 60 Hz menyala 60 kali per detik. Gerakan baru mulus kalau setiap nyala mendapat tepat satu gambar baru. Kalau dua gambar tiba di antara dua nyala, yang satu tidak pernah terlihat, dan nyala berikutnya tidak punya gambar baru. Penghitungnya tetap menulis 60, tetapi mata melihatnya tersendat. Tiga hal menjaga iramanya:

- **Monitor PC dibuat seirama.** Untuk laptop 60 Hz, PC memakai 120 Hz dan bukan 165 Hz: yang dikirim tepat setiap gambar kedua. Dari 165 Hz kadang yang kedua, kadang yang ketiga.
- **PC mengirim menurut ketukan.** Gambar yang datang terlalu cepat menunggu beberapa milidetik sampai gilirannya, dan tidak dibuang.
- **Laptop menampilkan menurut giliran.** Gambar baru dilukis setelah yang sebelumnya tampil. Kalau semuanya ternyata menunggu terlalu lama, satu nyala dilewati supaya jedanya kembali pendek.

## 9. Angka hasil ukur

Diukur di PC rumah: RTX 3070, i5-14400F, monitor 2560x1440 165 Hz, dengan kedua sisi berjalan di PC yang sama. Artinya semua kerja kedua komputer sudah terhitung, tetapi perjalanan di internet belum. Laptopnya sendiri belum diukur.

| Yang diukur | Hasil |
|---|---|
| Dari layar PC sampai diserahkan ke monitor, 60 gambar per detik | 4 ms |
| Dari layar PC sampai menjadi cahaya, 60 gambar per detik | 8,4 ms; 95 dari 100 gambar di bawah 11,2 ms |
| Yang sama, 160 gambar per detik | 8,9 ms; 95 dari 100 di bawah 11,8 ms |
| Game ringan | 165 fps, jeda 6 ms, sekitar 31 Mbps |
| Prosesor dan kartu grafis sama-sama penuh | 113 sampai 118 fps, jeda 8 sampai 9 ms |
| Memadatkan satu gambar 2560x1440 | 2,3 ms |
| Dari tersambung sampai gambar pertama | 0,07 sampai 0,17 detik; sekitar 1,2 detik kalau layar berganti ukuran |
| Lewat internet sungguhan, dari PC ini ke dirinya sendiri | Ditemukan 3,5 detik setelah dibuka, tersambung dalam 0,3 detik |

Perjalanan gambar lewat jalur internet tiruan, sudah termasuk jarak jalurnya sendiri:

| Jalur | Jarak sekali jalan | Separuh gambar tiba dalam | 95 dari 100 tiba dalam |
|---|---|---|---|
| 100 Mbps | 5 ms | 12 ms | 12 ms |
| 30 Mbps | 15 ms | 21 ms | 21 ms |
| 30 Mbps, 3 % paket hilang | 15 ms | 37 ms | 57 sampai 63 ms |
| 6 Mbps, router dengan gudang besar, 1 % hilang | 15 ms | 40 sampai 44 ms | 79 sampai 85 ms |

Kelancaran di layar 1920x1080 60 Hz, lewat jalur tiruan yang goyah seperti Wi-Fi: jedanya berubah-ubah sampai 8 ms, dan sesekali macet 40 ms. Selama 6 detik dikirim 60 gambar per detik:

| Jalur | Gambar baru per detik, versi 0.3.0 | Versi 0.3.1 | Gambar yang tertahan lebih dari satu nyala |
|---|---|---|---|
| 60 Mbps | 58,5 | 59,7 | dari 8 menjadi 2 |
| 25 Mbps | 44,0 | 59,5 | dari 50 menjadi 5 |
| 15 Mbps | 32,7 | 59,3 | dari 67 menjadi 6 |
| 8 Mbps | 30,7 | 55,2 | dari 70 menjadi 21 |

Jendela yang muncul dan hilang, di layar yang tadinya diam. Animasinya 13 gambar dalam 0,2 detik; disebut utuh kalau paling sedikit 12 di antaranya sampai. Jalurnya memutar ulang rekaman lima menit dari Wi-Fi sungguhan, yang sering macet 40 sampai 120 ms:

| Yang ditiru | Versi 0.3.1 | Versi 0.3.2 |
|---|---|---|
| Bandwidth limit 10 Mbps, jalur 20 Mbps | 89 % utuh | 94 % |
| Bandwidth limit 30 Mbps, jalur 20 Mbps | 79 % | 90 % |
| Bandwidth limit 30 Mbps, jalur 8 Mbps | 65 % | 81 % |
| Bandwidth limit 30 Mbps, jalur 20 Mbps tanpa macet | 0 % | 98 % |
| Keterlambatan mouse, separuh gerakannya | 12 sampai 17 ms | 6 sampai 7 ms |
| Keterlambatan mouse, 90 dari 100 gerakan di bawah | 49 sampai 95 ms | 35 sampai 72 ms |
| Menyalin gambar 2 MB dari laptop, 0,5 % paket hilang | 4,3 sampai 5 detik | 1,7 detik |

Macet yang berasal dari Wi-Fi sendiri tetap terasa: selama itu tidak ada program yang bisa mengirim apa pun.

Prosesor PC yang penuh (16 prosesor logis, 65 pekerjaan sekaligus). Yang diukur adalah ping dari PC, pergi-pulang:

| Keadaan | Ke router di rumah | Ke laptop di luar, lewat Tailscale |
|---|---|---|
| Prosesor longgar | 0,5 ms | 9 ms |
| Penuh, versi 0.3.1 | 15 sampai 97 ms | 44 sampai 239 ms |
| Penuh, versi 0.3.2, sejak 2 sampai 4 detik setelah mulai penuh | 0,4 sampai 0,6 ms | 9 sampai 12 ms |

Ketiga tabel terakhir memakai alat ukur sementara yang tidak disimpan di kode. Cara mengulangi yang lain ada di README, bagian "Untuk pengembang". Hasilnya jauh lebih buruk kalau memori kartu grafis dipenuhi program lain, misalnya beberapa render sekaligus. Kartu grafisnya lalu berhenti menjawab semua program, termasuk Rustsec.

## 10. Keamanan

- Sambungan terkunci dengan TLS 1.3. Kunci identitas PC dihitung dari login, jadi laptop tahu bahwa yang menjawab memang PC Anda.
- Laptop membuktikan bahwa ia tahu loginnya. Bukti itu hanya berlaku untuk satu sambungan, jadi tidak ada gunanya kalau disadap. Siapa pun yang tidak bisa membuktikannya diputus sebelum bisa melakukan apa pun.
- Yang disimpan di komputer adalah hasil hitungan dari kata sandi, bukan kata sandinya, dan dikunci oleh Windows untuk pengguna itu saja.
- Setiap kiriman punya batas ukuran, supaya tidak ada yang bisa memenuhi memori.
- Windows tidak membiarkan program memakai jendela program lain yang haknya lebih tinggi: klik ke jendela itu hilang tanpa pesan kesalahan, dan selama jendela itu ada di depan semua klik dan ketikan hilang, ke mana pun tujuannya. PC membandingkan hak pemilik jendela dengan haknya sendiri (`rights.rs`). Kalau yang diklik jendela lain, jendela itu dinaikkan dulu ke depan supaya kliknya sampai; tombol Windows menaikkan desktop. Kalau yang diklik memang jendela administrator, penonton diberi tahu. Kalau pemiliknya mau, Rustsec memulai dirinya sekali lagi sebagai administrator.
- Menaikkan jendela hanya boleh dilakukan program yang terakhir memegang mouse, atau program yang baru dinyalakan. Kalau yang terakhir memegangnya orang di depan PC, Rustsec menyalakan dirinya sekali lagi (`rustsec.exe raise <jendela>`) hanya untuk itu, kira-kira 0,1 detik.
- Tombol yang dilepas selama jendela itu di depan tetap dianggap tertekan oleh Windows. Karena itu semuanya dilepas lagi begitu Windows mendengar, dan saat penonton pergi desktop dinaikkan dulu.
- Titik terlemahnya kata sandi yang mudah ditebak. Orang bisa mencoba tebakan di komputernya sendiri, sekitar 0,1 detik per tebakan. Empat kata acak membuatnya sia-sia.

## 11. Peta kode

Hampir setiap file dibuka dengan satu kalimat tentang gunanya.

| Bagian | Isinya |
|---|---|
| `crates/rustsec-protocol` | Login dan kuncinya, bahasa antara kedua komputer, pemadatan suara |
| `crates/rustsec-net` | Menemukan PC, menyambung, menjaga kecepatan |
| `crates/rustsec-capture` | Semua urusan dengan Windows: layar, video, suara, papan klip, mouse, keyboard, gamepad |
| `crates/rustsec-app` | `rustsec.exe`: jendela utama, sisi PC (`host.rs`, `feed.rs`), sisi laptop (`client.rs`, `viewer.rs`, `painter.rs`) |
| `crates/rustsec-android-ffi` dan `android` | Aplikasi HP. Sambungannya memakai kode yang sama dengan laptop |

## 12. Yang sengaja tidak ada

- **Server sendiri.** Layanan umum n0 cukup untuk pemakaian pribadi. Kalau suatu saat berhenti atau terlalu lambat, iroh bisa memakai perantara milik sendiri.
- **Paket cadangan untuk yang hilang.** Versi lama mengirim sampai 35 % data tambahan. QUIC mengirim ulang hanya yang benar-benar hilang, dan hasilnya terlihat di tabel jalur tiruan.
- **Layanan Windows.** Dengan itu layar terkunci dan jendela izin bisa ditampilkan, tetapi Rustsec lalu berjalan dengan hak tertinggi di PC. Ini langkah berikutnya yang masuk akal kalau batas itu mengganggu.
- **Kode khusus NVIDIA untuk video.** Dipakai jalur umum Windows, yang juga ada untuk kartu Intel dan AMD. Yang sudah dicoba sebagai pengirim baru NVIDIA.
