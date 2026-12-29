# Warchiver

Warchiver je menadžer arhiva za Linux napisan u Rustu. Ima grafički interfejs u Slintu i komande za terminal, skripte i menadžere datoteka.

**0.1.0 · rana razvojna verzija** · [Plan razvoja](TODO.md) · [Arhitektura](docs/ARCHITECTURE.md)

![Warchiver na srpskom sa primerom sadržaja arhive](docs/warchiver.png)

## Podešavanja

Otvori **Settings → Language → Srpski (latinica)** i klikni na **Save**. Prečica za podešavanja je `Ctrl+,`. Pri prvom pokretanju Warchiver bira srpski za sistemski jezik `sr`, a za ostale jezike engleski.

Možeš izabrati svetlu ili tamnu temu i prostran ili kompaktan spisak datoteka. Warchiver pamti ova tri izbora u `$XDG_CONFIG_HOME/warchiver/settings.conf`, podrazumevano `~/.config/warchiver/settings.conf`. Komande u terminalu i detaljne poruke jezgra ostaju na engleskom.

## Rad u grafičkom interfejsu

- **Otvori → Izaberi…** otvara sistemski dijalog za izbor arhive. Možeš i da prevučeš jednu arhivu sa prepoznatljivim nastavkom na glavni prozor.
- **Nova arhiva** nudi izbor datoteka i direktorijuma preko dugmadi **Datoteke…** i **Fascikle…**. Dugme **Izaberi…** uz putanju arhive bira gde će biti sačuvana.
- Prevlačenje više stavki, jednog direktorijuma ili obične datoteke na glavni prozor otvara nov spisak za pakovanje. Dok je dijalog za kreiranje otvoren, prevučene stavke se dodaju spisku, uključujući arhive. Pakovanje počinje tek nakon klika na **Napravi**.
- U dijalogu **Raspakuj** izaberi odredište preko **Izaberi…** ili prevuci jedan direktorijum na dijalog. Za grupno raspakivanje koristi komandu ispod.

Na Linuxu sistemski dijalozi koriste XDG Desktop Portal uz odgovarajući dodatak za desktop ili Zenity. Putanje možeš upisati i ručno.

Klik na fasciklu širi ili skuplja njenu granu stabla. Ako si u ravnoj listi ili rezultatima pretrage, klik na fasciklu otvara njenu putanju u stablu i uklanja filter. Za izbor bez otvaranja koristi Ctrl ili Shift uz klik.

## Pregled arhive unutar arhive

Dvoklik na arhivu u spisku ili taster Enter otvara njen sadržaj u istom prozoru. Na primer, iz ZIP-a možeš otvoriti Arch paket `.pkg.tar.zst` i zatim pogledati njegovu datoteku `.PKGINFO`. Dugme **Nazad** ili taster Backspace vraća te na prethodni nivo. Podrazumevano odredište za raspakivanje ostaje uz spoljnu arhivu.

Warchiver privremeno izdvaja izabranu unutrašnju arhivu u privatni direktorijum i briše ga pri povratku ili normalnom zatvaranju. Dozvoljena su četiri nivoa i najviše 512 MiB po unutrašnjoj arhivi. Unutrašnje arhive su samo za čitanje. Za šifrovane ili višedelne unutrašnje arhive prvo izdvoji sve potrebne datoteke. Pregled teksta podržava UTF-8 do 256 KiB. Program ne pokreće pregledane datoteke.

```sh
warchiver list spolja.zip --inside aplikacija.pkg.tar.zst
warchiver preview spolja.zip README.txt
```

## Izmena ZIP arhive

Otvori običnu nešifrovanu ZIP arhivu, pa izaberi **Dodaj u ZIP…** za dodavanje datoteka i fascikli u koren. Ako ime već postoji, operacija se prekida. Za brisanje označi stavke i izaberi **Obriši…** ili Delete. Potvrda za fasciklu obuhvata njen sadržaj. Uspešna izmena zamenjuje original i ne čuva njegovu rezervnu kopiju.

```sh
warchiver add projekat.zip beleške.txt slike
warchiver remove projekat.zip beleške.txt --yes
```

## Kreiranje delova

U dijalogu **Nova arhiva** izaberi veličinu u polju **Podela na delove**. Za delove od 100 MiB u terminalu koristi:

```sh
warchiver compress-to kopija.7z dokumenti --split-mib 100 --headless
```

Nastaju `kopija.7z.001`, `kopija.7z.002` i ostali potrebni delovi. Sačuvaj ih zajedno. Tokom rada treba mesta za privremenu arhivu i za delove. Postojeći delovi se ne prepisuju. Za ZIP ovo je podela toka na numerisane delove, različita od višediskovnog ZIP formata `.z01`.

## Raspakivanje više arhiva

Ako izabereš `slike.zip`, `backup.7z.001` i `backup.7z.002`, Warchiver prepoznaje dva posla. Delove iste arhive čita zajedno bez pravljenja spojene kopije na disku. Ako jedan posao ne uspe, obrada ostalih se nastavlja.

```sh
warchiver extract-to izlaz slike.zip backup.7z.001 backup.7z.002 --headless
```

Podrazumevano svaka arhiva u grupi dobija svoj direktorijum. Za zajedničko odredište dodaj `--single-folder`. Ako datoteka već postoji, nova dobija drugo ime. Opcija `--overwrite` prihvata `rename`, `skip`, `overwrite` i `error`.

## Podržani formati

| Format | Pregled, provera i raspakivanje | Kreiranje |
| --- | --- | --- |
| ZIP (Stored, Deflate) | Da | Da |
| TAR, TAR.GZ, TAR.BZ2, TAR.XZ, TAR.ZST | Da | Da |
| 7z | Da | Da (LZMA2) |
| GZ, BZ2, XZ, ZST bez TAR-a | Jedna datoteka | Ne |
| RAR4 i RAR5 (jedan deo, bez lozinke) | Da, uz ograničenja ispod | Ne |
| Višedelni RAR i višediskovni ZIP (.z01) | Samo prepoznavanje | Ne |

**RAR** koristi sistemski `libarchive`. Podrška za metode kompresije zavisi od instalirane biblioteke. Za proveru kontrolnih suma pokreni `warchiver test primer.rar` pre raspakivanja. Ta komanda zahteva i program `unrar`. Samo raspakivanje ne garantuje proveru kontrolnih suma. Veze u RAR arhivama se preskaču.

Za 7z koristi nivo kompresije od 0 do 9. Ako izvor sadrži simboličke veze, pakovanje u 7z se prekida. Za čuvanje veza izaberi TAR ili ZIP.

Obične podele toka poput `.001` i `.part01` razlikuju se od višediskovnog ZIP-a.

## Šifrovanje lozinkom

Pri kreiranju izaberi ZIP ili 7z i upiši istu lozinku u oba polja. Ako oba ostanu prazna, arhiva se kreira bez šifrovanja.

- **ZIP AES-256** šifruje sadržaj datoteka. Nazivi i struktura direktorijuma ostaju vidljivi.
- **7z AES-256** šifruje i zaglavlje, pa je lozinka potrebna i za pregled naziva.

U terminalu koristi `--encrypt`. Program traži lozinku dva puta bez prikazivanja unosa.

```sh
warchiver compress-to privatno.7z primer --encrypt --headless
warchiver compress-to privatno.zip primer --encrypt --headless
```

Ako je postavljena promenljiva `WARCHIVER_PASSWORD`, program koristi njenu vrednost bez pitanja. Pri kreiranju je i dalje potreban `--encrypt`. Za proveru i raspakivanje u Bash-u lozinku možeš uneti u privremenoj podljusci.

```bash
(
  read -rs -p 'Lozinka: ' WARCHIVER_PASSWORD
  echo
  export WARCHIVER_PASSWORD
  warchiver test privatno.7z && warchiver extract-to izlaz privatno.7z --headless
)
```

## Arch Linux i desni klik

Za lokalnu izgradnju paketa iz kloniranog repozitorijuma potrebni su `base-devel` i Git. Iz korena projekta pokreni kao običan korisnik:

```sh
cd packaging/arch
makepkg -si
```

[PKGBUILD](packaging/arch/PKGBUILD) koristi izvorni kod iz ovog repozitorijuma. Komanda `makepkg -s` pravi paket bez instaliranja aplikacije.

**Dolphin** učitava akcije iz `/usr/share/kio/servicemenus/`. Nakon instalacije ponovo pokreni Dolphin. Ako akcije nisu vidljive, proveri podešavanja kontekstnog menija.

**Thunar** čuva akcije po korisniku. Zatvori Thunar, zatim pokreni `warchiver-thunar install` bez sudo i ponovo otvori Thunar. Alat čuva rezervnu kopiju postojeće datoteke `uca.xml` u istom direktorijumu. Za uklanjanje samo Warchiver akcija pokreni `warchiver-thunar remove` pre deinstalacije paketa. Za alat je potreban Python.

| Akcija | Rezultat |
| --- | --- |
| Compress with Warchiver… | Otvara dijalog za pakovanje sa unapred izabranim datotekama i direktorijumima. |
| Extract here | Raspakuje svaku arhivu pored njene izvorne datoteke. |
| Extract to separate folders | Pravi poseban direktorijum za svaku arhivu pored nje. |
| Extract to… | Otvara sistemski dijalog i pravi zasebne direktorijume u izabranom odredištu. |

Za šifrovanu arhivu otvori Warchiver i unesi lozinku u dijalogu za raspakivanje. Za akciju **Extract to…** potreban je funkcionalan sistemski dijalog za izbor direktorijuma.

## Izgradnja i pokretanje

Potrebni su noviji stabilni Rust sa Cargo alatom, C alatni lanac, pkg-config i razvojne datoteke za liblzma (XZ) i libarchive sa RAR5 podrškom. Za grafički prikaz potrebna je desktop sesija.

```sh
git clone https://github.com/Kosava/Warchiver.git
cd Warchiver
cargo test --locked
cargo build --release --locked
export PATH="$PWD/target/release:$PATH"
warchiver --help
warchiver
```

Za integraciju sa desktopom pogledaj [warchiver.desktop](packaging/warchiver.desktop). Izvršna datoteka mora biti dostupna u PATH-u desktop sesije.

## Primer za terminal

```sh
mkdir -p primer
echo 'Pozdrav' > primer/tekst.txt
warchiver compress-to primer.zip primer --headless
warchiver compress-to primer.7z primer --level 5 --headless
warchiver list primer.zip
warchiver test primer.zip
warchiver extract-to izlaz primer.zip --headless
```

Za grafički pregled pokreni `warchiver open primer.zip`. Kod pakovanja i raspakivanja izostavi `--headless` za grafički prikaz posla.

## Bezbednost

Jezgro proverava putanje, ograničava količinu raspakovanih podataka i podrazumevano preskače simboličke veze. Za nepoznate arhive koristi nov privatni direktorijum. Ako drugi proces istovremeno menja odredište, između provere putanje i upisa postoji mogućnost trke. Komanda `test` proverava čitljivost arhive i ne otkriva zlonameran sadržaj.

## Licenca

Cargo manifest navodi MIT ili Apache-2.0 po izboru korisnika.
