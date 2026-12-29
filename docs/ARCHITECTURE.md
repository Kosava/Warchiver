# Warchiver — arhitektura

Brz, memorijski bezbedan menadžer arhiva u Rustu (Slint UI), namenjen sopstvenom WM-u i budućem file manageru.
Sav kod koji dodiruje **nepoverljive bajtove** nalazi se u `warchiver-core`; UI i CLI su tanki slojevi iznad.

## 1. Crate stack

| Crate | Čemu služi | Zašto baš on |
|---|---|---|
| `zip` 9 | ZIP čitanje/pisanje | `deflate` i `aes-crypto` za ZIP sa AES-256. Nazivi su javni. |
| `tar` | TAR čitanje/pisanje | Ne koristimo `unpack()` — svaki član ručno prolazi kroz naš sandbox |
| `flate2`, `bzip2`, `xz2`, `zstd` | gz / bz2 / xz / zst dekoderi | Standardni, održavani. `xz` ima memorijski limit (1 GiB), `zstd` ograničava prozor na 128 MiB (zaštita od memory-bomb) |
| `sevenz-rust2` | 7z čitanje i pisanje (LZMA2) | AES-256 za podatke i zaglavlje sa zasebnim parametrima za svaki tok |
| `tempfile` | Nasumična imena + O_EXCL privremenih fajlova | Nema predvidivih `/tmp` imena, auto-brisanje na grešku/otkazivanje |
| `thiserror` | Tipizirane greške u core-u | UI razlikuje `Password`, `Cancelled`, `MissingPart`, `LimitExceeded`… |
| `rfd` | Sistemski dijalozi | Izbor datoteka i direktorijuma na posebnoj niti. Winit događaji prevlačenja stižu kroz Slint. |
| `slint` + `slint-build` | GUI | Lagan, bez WebView-a; software/femtovg renderer, rad na X11 i Wayland-u |
| `clap` | CLI za file manager | `open`, `extract-here`, `extract-to`, `compress-to`, `list`, `test` |

**RAR** je podrazumevano uključen kroz Cargo opciju `rar` u jezgru. Sistemska biblioteka `libarchive` prosleđuje metapodatke i tok podataka postojećem kodu za proveru putanja i upis. RAR veze se ne kreiraju. Komanda `test` dodatno poziva `unrar t` radi provere kontrolnih suma. Warchiver ne isporučuje unrar. Jezgro bez RAR podrške može se testirati sa `cargo test -p warchiver-core --no-default-features`.

### Kako se uklapaju core + UI + file manager

```
file manager ──exec──▶ warchiver extract-here a.zip b.7z      (CLI, bez UI-a sa --headless)
              ──exec──▶ warchiver open x.tar.zst               (GUI)
                          │
              warchiver-ui (clap + Slint, worker niti)
                          │  samo javni API
              warchiver-core: list / extract / verify / create / batch::plan
                          │
   backends (zip, tar.*, 7z, RAR, gz/bz2/xz/zst) ◀── safety (Sandbox, Limits, sanitize)
```

UI nikad ne blokira: svaki posao ide na radnu nit (`spawn`), napredak stiže kroz `ProgressSink` (throttle 80 ms) → `upgrade_in_event_loop`, a **Cancel** je `CancelToken` (atomic) koji se proverava u svakoj petlji kopiranja.

## 2. Logika za više fajlova (`file1`, `file2`, `file3`)

**A) Višedelne arhive** (`multipart.rs`): ime fajla se parsira u šemu — `a.7z.001`, `a.tar.gz.part01`, `a.part1.rar`, `a.z01…+a.zip`, `a.rar+a.r00…`. Iz *bilo kog* dela otkriva se ceo skup; rupe se prijavljuju imenom (`MissingPart("a.7z.002")`) pre ekstrakcije.
Numeričke i `.partNN` podele se čitaju kao jedan `Read+Seek` tok (`MultiReader`) — nema spajanja na disk. Spanned ZIP i višedelni RAR se detektuju/validiraju, ali se ne raspakuju ugrađenim motorom (poruka objašnjava zaobilaznicu). Izgubljen *poslednji* deo se ne vidi po imenima; hvata se kao prekinut tok i poruka to kaže.

**B) Nezavisne arhive** (`batch.rs`):
1. Svi delovi jednog skupa → **jedan** posao (biranje `x.7z.001` i `x.7z.002` je i dalje jedan posao).
2. `SeparateFolders` (podrazumevano za >1): `dest/file1/`, `dest/file2/`, `dest/file3/`. Ime se pravi jedinstvenim (`file1`, `file1 (2)`) i protiv foldera koji već postoje na disku — nikad tihi merge.
3. `SingleFolder`: sve u `dest/`; sudar imena fajlova rešava `OverwritePolicy` (podrazumevano **Rename** → `name (1).ext`, ništa se ne gubi).
4. Jedna arhiva: „Smart" podfolder — pravi `dest/<ime>/` samo ako arhiva ima više od jedne stavke na vrhu (WinRAR: *Always*, ili *Never*).
5. Greška u jednom poslu ne zaustavlja ostale; otkazivanje zaustavlja sve.
6. „Kompresuj `file1 file2 file3` u jednu arhivu": `create()`; dva ulaza istog imena → greška (nema tihih sudara u arhivi).

## 3. Bezbednosni model (`safety.rs`, `extract.rs`)

| Pretnja | Odbrana | Test |
|---|---|---|
| Zip Slip / `..` / `/abs` / `C:\` / NUL | `sanitize_entry_path` **odbija** (ne „popravlja"); `\`→`/`, `.` i prazne komponente se izbacuju | `zip_slip_is_blocked…`, `skip_mode_…` |
| Pisanje „kroz" symlink | `Sandbox::ensure_dir` ide komponentu po komponentu, `lstat`, odbija symlink i fajl-na-putu-direktorijuma | `write_through_a_symlink_is_refused`, `preexisting_symlink…` |
| Symlink koji beži | Podrazumevano **Skip**; opcija `WithinRoot` pravi samo relativne linkove čiji cilj leksički ostaje u korenu | `escaping_symlink_refused…` |
| Hardlink / uređaji / fifo / sparse | Nikad se ne materijalizuju, prijavljuju se kao preskočeni | `symlinks_skipped_by_default…` |
| Zip bomba | `Limits`: ukupno bajtova, po stavci, broj stavki, odnos kompresije, dubina/dužina putanje; brojanje je na **stvarno** dekodiranim bajtovima, ne na deklarisanoj veličini | `zip_bomb_hits_limits` |
| Memory-bomb dekoder | xz limit 1 GiB, zstd prozor 128 MiB | — |
| Privremeni fajlovi | `tempfile` (nasumično ime, O_EXCL, 0600) u istom folderu → `rename` tek posle uspešnog čitanja do kraja (atomično) | `roundtrip…` (nema `.warchiver-*`) |
| Prekid/greška | Rollback: briše se samo ono što je ovaj poziv napravio | `cancellation_leaves_nothing_behind` |
| Opasne dozvole | Nikad setuid/setgid/sticky, nikad group/other-writable | — |
| Pad na lošem ulazu | Nema `unwrap/expect` u core-u; radna nit je u `catch_unwind` | `corrupt_and_garbage_input…` |

**Poznata ograničenja (iskreno):** provere su `lstat`-bazirane, pa lokalni napadač koji **istovremeno** menja odredišni folder može da dobije TOCTOU trku — ojačanje je `openat2(RESOLVE_BENEATH)`/`cap-std` na Linuxu (faza 3). Pregled unutrašnje arhive je ručan, do četiri nivoa i 512 MiB po nivou. `NestedArchive` drži privremeni direktorijum dok se korisnik ne vrati u roditeljsku arhivu.

## 4. Struktura projekta

```
warchiver/
├─ Cargo.toml                       workspace
├─ docs/ARCHITECTURE.md
└─ crates/
   ├─ warchiver-core/               bez UI zavisnosti, 29 testova
   │  ├─ src/{error,safety,format,multipart,io_util,backends,list,extract,create,batch,tree,progress,entry,util}.rs
   │  └─ tests/engine.rs            napadi + roundtrip + multipart + batch
   └─ warchiver-ui/                 binarni `warchiver`
      ├─ ui/main.slint              toolbar, lista/stablo, status/progres, dijalozi, Theme (dark/light)
      └─ src/{main,cli,gui}.rs
```

Prečice: `Ctrl+O` otvori · `Ctrl+N` nova · `Ctrl+E` raspakuj · `Ctrl+T` test · `Ctrl+F` filter · `Ctrl+L` stablo/lista · `Ctrl+A` sve · strelice/PgUp/PgDn kretanje (Shift = opseg) · `Enter`/`←`/`→` otvori/zatvori folder · `Esc` zatvori dijalog / otkaži posao.

## 5. Fazni plan

1. **MVP (gotovo u ovom repou):** listanje/ekstrakcija/test zip, tar.\*, 7z, gz/bz2/xz/zst; kreiranje zip, 7z i tar.\*; multipart (`.001`, `.partNN`); batch; sigurnosni sloj + testovi; Slint UI + CLI.
2. **Formati i višedelnost:** spanned ZIP (čitač koji razume diskove), višedelni RAR, izmena drugih formata pored nešifrovanog ZIP-a, `max_nested_depth` + opcija „raspakuj ugnežđene".
3. **Integracija i doterivanje:** single-instance preko Unix socketa ili D-Bus-a (`zbus`) tako da FM šalje poslove u već otvoren prozor; `.desktop` + MIME + kontekst-meni akcije; `openat2`/`cap-std` ojačanje; kolone sortiranja; lokalizacija (sr/en); fuzzing (`cargo-fuzz`) nad `walk()`.
