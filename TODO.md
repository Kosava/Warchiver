# Plan razvoja Warchivera

Prvi cilj je pouzdano raspakivanje grupe arhiva iz Linux menadžera datoteka. Verzije ispod su predlog prioriteta.

## 0.1.x — pouzdanost i prva distribucija

- [ ] Vezati upis za otvoreni direktorijum preko cap-std ili openat2 i proveriti ponašanje kada se odredište promeni tokom rada.
- [ ] Pokriti CLI integracionim testovima za ZIP, nedostajući deo, mešovitu grupu i izlazne kodove.
- [ ] Uvesti Linux CI koji gradi program i pokreće cargo test --locked.
- [x] Omogućiti pokretanje iz menija bez argumenta i otvaranje datoteke preko .desktop unosa.
- [x] Dodati lokalni PKGBUILD za Arch Linux x86_64.
- [ ] Ručno proveriti desni klik u Dolphinu i Thunaru na stvarnoj desktop sesiji.
- [ ] Dodati tekstove obe licence iz Cargo manifesta i uputstvo za instalaciju paketa.
- [ ] Ručno proveriti otvaranje, izbor stavki, prekid i greške na X11 i Waylandu.

## 0.2 — svakodnevni rad

- [x] Dodati ikonicu aplikacije, alatnu traku i ikone u spisku datoteka.
- [x] Omogućiti izbor jezika, teme i gustine prikaza uz pamćenje podešavanja.
- [ ] Prevesti detaljne poruke grešaka jezgra i pomoć u terminalu.

- [x] Dodati sistemski dijalog za izbor datoteka i prevlačenje više arhiva u prozor.
- [x] Dodati pregled i raspakivanje pojedinačnih nešifrovanih RAR arhiva preko libarchive.
- [ ] Proveriti dodatne metode RAR kompresije, solid arhive i šifrovane arhive.
- [ ] Dodati podršku za višedelne RAR arhive.
- [x] Omogućiti kreiranje 7z iz grafičkog interfejsa i terminala.
- [ ] Proveriti razmenu arhiva sa zvaničnim 7-Zip-om.
- [x] Dodati kreiranje šifrovanih ZIP i 7z arhiva i testove za pogrešnu lozinku.
- [x] Pripremiti akcije za Dolphin i Thunar za raspakivanje ovde i u izabrani direktorijum.

- [x] Dodati i obrisati stavke u običnom ZIP-u uz proveru pre zamene originala.
- [x] Otvarati unutrašnje arhive, vraćati se na prethodni nivo i pregledati UTF-8 tekst.
- [x] Kreirati numerisane delove uz zaštitu od prepisivanja.

## Kasnije

- [ ] Podržati višediskovni ZIP i prijaviti koji disk nedostaje.
- [ ] Proširiti izmenu arhiva na druge formate i dodati podršku za šifrovane unutrašnje arhive.
- [ ] Izmeriti vreme, vršnu potrošnju RAM-a i veličinu izlaza za mnogo malih datoteka i jednu veliku. Uz rezultate objaviti hardver, verzije, algoritme i nivoe kompresije.
