// prettier-ignore
/** Polish help content (lazy-loaded on language switch). */
const HELP_PL: Record<string, string> = {
  '/devices': `## Urządzenia

Wyświetlaj i zarządzaj wszystkimi urządzeniami w sieci. Urządzenia online są obecnie połączone, urządzenia offline łączyły się wcześniej, ale nie są teraz aktywne.

### Nazwa

Nazwa hosta urządzenia lub przypisana przez Ciebie niestandardowa nazwa. Kliknij, aby wyświetlić szczegóły i skonfigurować urządzenie.

### Połączenie

Sposób, w jaki urządzenie łączy się z siecią (Ethernet, Wi-Fi lub przychodzący VPN).

### Adres MAC

Unikalny identyfikator sprzętowy interfejsu sieciowego urządzenia.

### Adres IP

Przypisane urządzeniu adresy IPv4 i IPv6. Klient połączony przez przychodzący VPN pokazuje adres przydzielony mu przez VPN, we własnej podsieci VPN, chyba że lista klientów VPN oznacza go jako „Stary adres”.

### Dane i prędkość

Wykorzystanie przepustowości i bieżące prędkości transferu. Przydatne do identyfikacji intensywnych użytkowników sieci.`,
  '/devices/device': `## Urządzenia

Wyświetl informacje o urządzeniu i skonfiguruj ustawienia.

### Podsumowanie

Wyświetla bieżący stan urządzenia, typ połączenia, profil bezpieczeństwa oraz adresy IP. Ikona kłódki oznacza zarezerwowany adres IPv4.

### Wykorzystanie danych

Pokazuje historyczne wykorzystanie sieci przez to urządzenie. Użyj listy rozwijanej, aby wyświetlić różne okresy czasu. Pobieranie pokazane jest na niebiesko, wysyłanie na zielono.

### Nazwa

Przypisz niestandardową nazwę, aby łatwo zidentyfikować to urządzenie. Jeśli pozostawisz puste, użyta zostanie nazwa hosta urządzenia. Tekst zastępczy pokazuje, jaka nazwa zostanie zastosowana domyślnie.

### Zarezerwowany IP

Zarezerwuj adres IP, aby przypisać stały adres IPv4, który nie zmieni się między ponownymi uruchomieniami. Przydatne dla serwerów, drukarek, urządzeń NAS lub wszystkiego, do czego potrzebujesz dostępu pod spójnym adresem IP. Adresów IPv6 nie można rezerwować: każde urządzenie samo wybiera swój adres IPv6, więc router nie ma na to wpływu.

### Uprawnienia

**Zezwól na automatyczne przekierowanie portów**: Pozwala temu urządzeniu otwierać i odnawiać własne przekierowania portów przez UPnP/PCP (używane przez serwery StartOS, konsole do gier itp.). Domyślnie wyłączone; aktywne przekierowania pojawiają się na stronie Opublikowane porty.

**Zezwól na publikowanie rekordów DNS**: Pozwala temu urządzeniu publikować w routerze nazwy DNS wskazujące na nie samo, dzięki czemu każde urządzenie w Twojej sieci może je rozwiązywać (używane przez serwery StartOS dla domen prywatnych). Domyślnie wyłączone; opublikowane nazwy pojawiają się pod ustawieniami.

**Zezwalaj na ogłoszenia routera IPv6**: Pozwala temu urządzeniu ogłaszać trasy IPv6 innym Twoim urządzeniom (wymagane przez routery brzegowe Thread, takie jak Apple TV, HomePod lub Home Assistant). Domyślnie wyłączone.

### Zapomnij

Usuwa urządzenie offline z listy urządzeń. Wszelkie niestandardowe nazwy lub ustawienia zarezerwowanego IP zostaną utracone. Jeśli urządzenie połączy się ponownie, pojawi się jako nowe urządzenie.`,
  '/ethernet': `## Ethernet

Każdy port przypisuje podłączonym do niego urządzeniom profil bezpieczeństwa albo deleguje ten wybór do przełącznika zarządzalnego.

### Port

Fizyczny port: port Ethernet (np. eth0, eth1) lub port USB z adapterem USB–Ethernet (np. usb_eth0). Port USB pojawia się, gdy po raz pierwszy zostanie do niego podłączone urządzenie sieciowe, i zachowuje swój profil, gdy nic nie jest podłączone. Każdy port koncentratora USB jest osobnym portem USB.

**WAN** oznacza port połączony z modemem lub siecią nadrzędną. Nie ma on profilu bezpieczeństwa. Tylko jeden port może być jednocześnie portem WAN i musi to być port Ethernet.

**Nie połączono** oznacza port USB bez podłączonego adaptera. Usuń go przyciskiem kosza; pojawi się ponownie, w profilu Admin, gdy następnym razem zostanie do niego podłączony adapter.

### Profil bezpieczeństwa

Profil bezpieczeństwa, do którego dołączają urządzenia podłączone do portu. Jego zmiana na chwilę rozłącza port, a większość podłączonych urządzeń łączy się ponownie w nowym profilu w ciągu kilku sekund. **Zarządzaj profilami** otwiera stronę profili, aby je dodać lub edytować.

### Deleguj

Przekazuje wybór profilu przełącznikowi zarządzalnemu podłączonemu do portu. Port przenosi każdy profil bezpieczeństwa jako tagowany VLAN, a o tym, do którego profilu należy każdy z portów przełącznika, decydują jego własne ustawienia – każdy, kto może zalogować się do przełącznika, ma więc dostęp do wszystkich profili. Ruch docierający do portu bez tagu VLAN nie uzyskuje dostępu. Niedostępne dla portów USB.

Port delegowany wyświetla **Przełącznik zarządzalny**, a jego przycisk **Identyfikatory VLAN** pokazuje identyfikator VLAN każdego profilu. Skonfiguruj przełącznik z użyciem tych identyfikatorów.

### Zmień port WAN

Przenosi WAN na inny port Ethernet. Powoduje to przerwanie połączenia internetowego i chwilowy restart sieci. Podłącz modem do nowego portu WAN przed potwierdzeniem.`,
  '/ethernet/dialog': `## Zmień port WAN

Wybierz nowy port Ethernet, który będzie pełnił rolę połączenia WAN (internetowego). Bieżący port WAN jest wstępnie zaznaczony.

Zmiana portu WAN natychmiast przerwie połączenie internetowe i na chwilę zrestartuje sieć. Upewnij się, że modem lub kabel sieci nadrzędnej jest podłączony do nowego portu przed potwierdzeniem.`,
  '/inbound': `## Przychodzące VPN

Serwery VPN to aplikacje, które zapewniają bezpieczny i szyfrowany dostęp do wewnętrznych zasobów sieciowych, umożliwiając klientom tworzenie przychodzącego połączenia z siecią w bezpieczny sposób przez internet z dowolnego miejsca na świecie.

### Profil bezpieczeństwa

Wyświetla uprawnienia dostępu ustawione dla urządzenia. Zarządza i kontroluje, do czego urządzenie może mieć dostęp w sieci za pomocą profilu bezpieczeństwa lub harmonogramu.

### Port

Port sieciowy, na którym serwer VPN nasłuchuje połączeń przychodzących.

### Podsieć

Podsieć /24, którą router przydzielił adresom klientów tego VPN, wziętą z górnej części bloku sieci. Nie można jej zmienić, ponieważ używa jej konfiguracja każdego klienta. VPN utworzony, zanim każdy VPN miał własną podsieć, otrzymuje ją po dodaniu lub ponownym wystawieniu pierwszego klienta.`,
  '/inbound/dialog': `## Przychodzące VPN

### Etykieta

Jasna i opisowa nazwa serwera VPN, taka jak „Biurowy serwer VPN” lub „Domowy serwer VPN”, aby odróżnić go od innych połączeń VPN.

### Punkt końcowy

Adres IP lub nazwa domeny, pod którą serwer VPN jest osiągalny dla klientów łączących się przez internet.

### Profil bezpieczeństwa

Początkowy zestaw praw dostępu i ograniczeń przypisany klientom, gdy łączą się z serwerem VPN. Wybierz wcześniej utworzony profil lub harmonogram, albo utwórz nowy. Profil jest ustalony po utworzeniu serwera; aby przenieść VPN do innego profilu, usuń go i dodaj nowy.

### Port

Port sieciowy, na którym serwer VPN nasłuchuje połączeń przychodzących. Powszechnie używanym portem dla WireGuard jest 51820.`,
  '/inbound/client': `## Przychodzące VPN

Zarządzaj urządzeniami klienckimi dla tego serwera VPN.

### Nazwa

Wybrana nazwa ułatwiająca identyfikację przeznaczenia urządzenia klienckiego.

### Adres IP

Adres urządzenia klienckiego w sieci VPN. Urządzenia oznaczone jako „Stary adres” zostały dodane, zanim sieć VPN miała własną podsieć, i używają adresu z sieci profilu. Wystaw ponownie konfigurację każdego takiego urządzenia, które korzysta z VPN w domu: do tego czasu może tracić połączenie z urządzeniami w Twojej sieci. „Wystaw konfigurację ponownie” przenosi je do podsieci VPN; urządzenie potrzebuje wtedy nowej konfiguracji.

### Routing

Pokazuje tryb routingu ruchu klienta. „Cały ruch” kieruje cały ruch internetowy przez tunel VPN. „Tylko LAN” kieruje przez tunel jedynie ruch sieci lokalnej. Aby go zmienić, usuń klienta i dodaj go ponownie z wybranym trybem routingu.`,
  '/inbound/client/dialog-add': `## Przychodzące VPN

### Etykieta

Jasna i opisowa nazwa urządzenia klienckiego, taka jak „Laptop Jana” lub „Telefon biurowy”, aby odróżnić je od innych urządzeń.

### Adres IP

Adres urządzenia klienckiego we własnej podsieci VPN. Proponowany jest następny wolny adres.

### Klucz publiczny

Klucz publiczny WireGuard dla urządzenia klienckiego. Jeśli pozostawisz puste, para kluczy zostanie wygenerowana automatycznie. Wprowadź istniejący klucz publiczny, jeśli urządzenie klienckie ma już skonfigurowany klucz.

### Kieruj cały ruch przez tunel

Po włączeniu cały ruch internetowy klienta jest kierowany przez tunel VPN. Po wyłączeniu (domyślnie) przez tunel przechodzi tylko ruch przeznaczony do sieci lokalnej, a klient korzysta z własnego połączenia internetowego dla wszystkiego pozostałego.`,
  '/inbound/client/dialog-config': `## Konfiguracja klienta

Konfiguracja WireGuard dla tego urządzenia klienckiego. Użyj jej, aby skonfigurować połączenie VPN na kliencie.

### Plik

Wyświetla konfigurację jako tekst. Użyj przycisku kopiowania, aby skopiować ją do schowka, lub przycisku pobierania, aby zapisać ją jako plik <code>wireguard.conf</code> , który można bezpośrednio zaimportować do aplikacji WireGuard.

### QR

Wyświetla konfigurację jako kod QR, gdy router wygenerował klucz prywatny urządzenia. Zeskanuj go aplikacją mobilną WireGuard, aby skonfigurować urządzenie klienckie bez ręcznego wprowadzania.`,
  '/inbound/client/dialog-rename': `## Zmień nazwę klienta

### Nazwa

Wprowadź nową nazwę dla tego urządzenia klienckiego VPN. Użyj czegoś opisowego, takiego jak „Laptop Jana” lub „Telefon biurowy”, aby łatwo zidentyfikować urządzenie na liście klientów.`,
  '/lan/ipv4': `## LAN – IPv4

### Blok sieci

Prywatny blok IP /16 dla Twojej sieci. Każdy profil bezpieczeństwa otrzymuje własną podsieć /24 w obrębie tego bloku, a każdy przychodzący VPN kolejną /24 z górnej części bloku dla swoich klientów. Blok mieści maksymalnie 256 podsieci po 254 urządzenia każda.

### IP routera

Adres LAN routera to brama podsieci profilu bezpieczeństwa Admin. Blok sieci określa pierwsze dwa oktety, a pole Podsieć profilu Admin określa trzeci. Ostatni oktet pozostaje bez zmian.`,
  '/lan/ipv6': `## LAN – IPv6

### IPv6

Po włączeniu urządzenia w Twojej sieci będą otrzymywać adresy IPv6 za pośrednictwem SLAAC (bezstanowa autokonfiguracja adresów). Jest to standardowa metoda przypisywania adresów IPv6.

IPv6 umożliwia bezpośrednią osiągalność Twoich urządzeń z internetu bez NAT, co jest przydatne do hostowania usług lub aplikacji peer-to-peer.

### Długość prefiksu

Długość prefiksu określa rozmiar przestrzeni adresowej IPv6 Twojej sieci LAN. Wybierz wartość od /48 do /64, nie krótszą niż prefiks delegowany przez dostawcę. Podsumowanie pokazuje ten rozmiar jako **Delegowany prefiks** (**Brak**, gdy nie ma delegacji).

Na przykład przy delegacji /56 możesz użyć /56, /60 lub /64 dla swojej sieci LAN; przy delegacji /64 użyj /64. Dla większości sieci domowych zalecany jest prefiks /64.`,
  '/outbound': `## Wychodzące VPN

Wychodzące VPN kierują Twój ruch internetowy przez szyfrowane tunele do zdalnych serwerów, zwiększając prywatność i bezpieczeństwo.

### Po co używać wychodzących VPN?

-   Ukryj swój adres IP przed witrynami i usługami
-   Szyfruj ruch w niezaufanych sieciach
-   Uzyskaj dostęp do treści z ograniczeniami geograficznymi
-   Zapobiegaj śledzeniu przez ISP

### Łańcuchowanie VPN

Kieruj jeden VPN przez drugi w celu dodatkowej prywatności. Twój ruch przechodzi przez wiele serwerów, co utrudnia wyśledzenie go z powrotem do Ciebie. Pamiętaj, że łańcuchowanie zwiększa opóźnienia.

### Rozpoczęcie pracy

Prześlij plik konfiguracyjny WireGuard od swojego dostawcy VPN (Mullvad, ProtonVPN, IVPN itp.), aby utworzyć nowego klienta VPN.`,
  '/outbound/vpn': `## Wychodzące VPN

<details><summary>Etykieta</summary> Przyjazna nazwa identyfikująca to połączenie VPN. Użyj czegoś opisowego, jak „Mullvad Szwecja” lub „Praca VPN”. </details> <details><summary>Łączy się przez</summary> Jak ten VPN dociera do własnego serwera VPN:<ul><li><b>Internet:</b> Bezpośrednio przez internet.</li><li><b>Inny VPN:</b> Przez tunel innego VPN, dla dodatkowej prywatności. Twój ruch jest szyfrowany wielokrotnie i przechodzi przez wiele serwerów, a następnie wychodzi do internetu z serwera tego VPN.</li></ul><b>Uwaga:</b> Łańcuchowanie VPN zwiększa opóźnienia i może zmniejszyć prędkości. </details> <details><summary>DNS</summary> Serwery DNS, których używają profile kierowane przez tę sieć VPN, gdy dziedziczą DNS z systemu. Ich zapytania zawsze przechodzą przez tunel, a gdy te serwery zawiodą, wyszukiwanie nazw kończy się niepowodzeniem zamiast trafić do innych serwerów.<ul><li>Co najmniej jeden serwer musi być włączony.</li><li>Usunięcie ostatniego serwera wstawia na jego miejsce 1.1.1.1 od Cloudflare przez DoT albo jego adres IPv6 2606:4700:4700::1111, gdy tunel nie ma adresu IPv4.</li><li>Metoda, ustawienie DNSSEC i ustawienia każdego serwera działają jak w Ustawienia WAN › DNS.</li></ul> </details> <details><summary>Ścieżka połączenia</summary> Pokazuje szyfrowane tunele, przez które przechodzi Twój ruch w drodze do internetu. Każdy tunel zaczyna się na routerze i kończy na swoim serwerze VPN. Gdy ten VPN łączy się przez inny, jego tunel biegnie wewnątrz tamtego: serwer tamtego VPN otwiera tunel zewnętrzny i przekazuje wewnętrzny do serwera tego VPN, skąd Twój ruch wychodzi do internetu.</details>`,
  '/outbound/dialog': `## Wychodzące VPN

Klienci VPN tworzą wychodzące połączenie z serwerem VPN, umożliwiając urządzeniom wysyłanie i odbieranie danych tak, jakby były bezpośrednio połączone z siecią prywatną. Maskuje Twój adres IP, omija ograniczenia geograficzne i chroni poufne dane w publicznych sieciach Wi-Fi.

### Etykieta

Jasna i opisowa nazwa połączenia VPN, taka jak „Mullvad Szwecja” lub „Praca VPN”, aby łatwo odróżnić je od innych połączeń.

### Konfiguracja WireGuard

Wklej konfigurację WireGuard od swojego dostawcy VPN lub upuść jej plik **.conf** w oknie dialogowym. Konfigurację możesz edytować przed dodaniem VPN. Konfiguracja zawiera adres serwera, klucze i ustawienia połączenia potrzebne do nawiązania tunelu. Większość dostawców (Mullvad, ProtonVPN, IVPN itp.) udostępnia pliki konfiguracyjne WireGuard do pobrania ze swojej witryny lub aplikacji.

Gdy **AllowedIPs** konfiguracji pomijają część internetu, okno dialogowe ostrzega, że profile kierowane przez ten VPN nie mogą dotrzeć do reszty internetu. **Pozwól osiągnąć każdy adres przez ten VPN** ustawia **AllowedIPs** na \`0.0.0.0/0\` i \`::/0\`, zachowując tylko te rodziny adresów, dla których tunel ma adres. Odznaczenie pola przywraca pierwotne **AllowedIPs**.

### Łączy się przez

Jak ten VPN dociera do własnego serwera VPN: bezpośrednio przez internet albo przez tunel innego VPN.

### DNS

Serwery DNS, których używają profile kierowane przez tę sieć VPN, gdy dziedziczą DNS z systemu. Ich zapytania zawsze przechodzą przez tunel, a gdy te serwery zawiodą, wyszukiwanie nazw kończy się niepowodzeniem zamiast trafić do innych serwerów.

-   Serwery DNS, które wymienia wiersz \`DNS =\` pliku konfiguracyjnego, wypełniają listę jako serwery DNS bez szyfrowania. Możesz je edytować, dodawać serwery i usuwać serwery, jak w Ustawienia WAN › DNS.
-   Metoda i ustawienia każdego serwera działają jak w Ustawienia WAN › DNS.
-   **DNSSEC:** Czy router sprawdza podpisy odpowiedzi tych serwerów i co robi, gdy sprawdzenie się nie powiedzie:

    -   **Nie sprawdzaj:** Odpowiedzi przechodzą bez sprawdzania. Urządzenia, które same sprawdzają DNSSEC, nadal otrzymują potrzebne im podpisy.
    -   **Sprawdzaj, nie blokuj:** Router sprawdza każdą odpowiedź. Odpowiedź, która nie przejdzie sprawdzenia, i tak dociera do urządzenia, ale bez oznaczenia, że została uwierzytelniona, a router zapisuje błąd w swoim dzienniku. Użyj tego trybu, aby sprawdzić, które domeny zablokowałby tryb „Wymuszaj”, zanim włączysz tryb „Wymuszaj”.
    -   **Wymuszaj:** Router sprawdza każdą odpowiedź i blokuje odpowiedź, która nie przejdzie sprawdzenia lub której nie może sprawdzić, więc urządzenie otrzymuje błąd zamiast adresu, który mógł zostać podrobiony. Domena z uszkodzonymi podpisami jest nieosiągalna, dopóki jej właściciel ich nie naprawi.

    Sprawdzanie zaczyna się, gdy zegar routera zostanie zsynchronizowany.
-   Gdy plik konfiguracyjny nie wymienia żadnego albo usuniesz ostatni serwer, listę wypełnia 1.1.1.1 od Cloudflare przez DoT albo jego adres IPv6 2606:4700:4700::1111, gdy tunel nie ma adresu IPv4.
-   **Dodaj VPN** wymaga co najmniej jednego włączonego serwera.`,
  '/profiles': `## Profile

Profile bezpieczeństwa definiują segmenty sieci z izolowanymi uprawnieniami. Każdy profil kontroluje dostęp do internetu i komunikację z innymi profilami w Twojej sieci lokalnej.

### Nazwa

Opisowa nazwa profilu bezpieczeństwa, taka jak „Goście” lub „Urządzenia IoT”.

### DNS

Których serwerów DNS używają urządzenia w tym profilu — systemowych („System”), własnych niestandardowych serwerów profilu („Niestandardowe”) lub, w przypadku kierowania przez VPN, serwerów VPN („VPN”).

### Wychodzący

Jak ruch z tego profilu dociera do internetu — bezpośrednio („Bezpośredni”) lub przez jednego z Twoich klientów VPN (pokazanego z nazwy).

### Dostęp LAN

Z którymi innymi profilami ten profil może się komunikować w sieci lokalnej — wszystkimi, tylko własnym lub wybraną białą listą.

### Dostęp WAN

Czy urządzenia w tym profilu mają dostęp do internetu, opcjonalnie ograniczony przez białą lub czarną listę adresów IP lub zakresów CIDR.`,
  '/profiles/dialog': `## Profile

Profile bezpieczeństwa definiują segmenty sieci z izolowanymi uprawnieniami. Każdy profil kontroluje dostęp do internetu i komunikację z innymi profilami w Twojej sieci lokalnej.

### Nazwa

Opisowa nazwa profilu bezpieczeństwa, taka jak „Goście” lub „Urządzenia IoT”.

### Podsieć

Trzeci oktet podsieci IPv4 tego profilu, wspólnej dla jego urządzeń Ethernet i Wi-Fi. Na przykład wartość 2 tworzy podsieć 192.168.2.0/24. Nie może to być podsieć innego profilu ani podsieć zarezerwowana dla klientów przychodzącego VPN.

### Podsieć przychodzącego VPN

Widoczna, gdy profil ma przychodzący VPN: podsieć /24, z której jego klienci VPN otrzymują adresy. Przydziela ją router i nie można jej zmienić, ponieważ używa jej konfiguracja każdego klienta.

### Dostęp LAN

Kontroluje, z którymi innymi profilami ten profil może się komunikować w sieci lokalnej. Wybierz „Wszystkie” dla pełnego dostępu, „Ten sam profil” dla izolacji lub „Biała lista”, aby wybrać poszczególne profile.

### Automatycznie dodawaj nowe profile do białej listy

Gdy dostęp LAN jest ustawiony na „Biała lista”, włączenie tej opcji przyznaje również dostęp do wszelkich profili utworzonych w przyszłości — przydatne dla profili administracyjnych, które powinny mieć dostęp do wszystkich segmentów sieci.

### Routing wychodzący

Wybierz, jak ruch z tego profilu dociera do internetu. Wybierz „Bezpośredni” dla normalnego dostępu do internetu lub „VPN”, aby kierować cały ruch profilu przez jednego z Twoich klientów VPN.

### Dostęp WAN

Czy urządzenia w tym profilu mają dostęp do internetu. Użyj „Białej listy” lub „Czarnej listy”, aby ograniczyć dostęp do określonych adresów IP lub zakresów CIDR, albo „Brak”, aby całkowicie zablokować internet.

### Harmonogram wyłączeń

Wyznaczone czasy, kiedy dostęp WAN (internetowy) jest zablokowany dla urządzeń w tym profilu. Poza tymi oknami obowiązują normalne reguły dostępu WAN profilu. Na przykład profil „Dzieci” może blokować dostęp WAN o 19:00 w dni szkolne i o 21:00 w weekendy, podczas gdy profil „Admin” zachowuje pełny dostęp 24/7.

Ta sekcja jest wyłączona, gdy dostęp WAN jest ustawiony na „Brak” — internet jest już zablokowany przez cały czas, więc nie ma czego harmonogramować. Wszelkie okna, które skonfigurowałeś, są zachowywane i ponownie zaczynają obowiązywać po włączeniu dostępu WAN.

### DNS

**Dziedzicz z systemu** używa pierwszej z tych możliwości, która ma zastosowanie:

-   **Profil kierowany bezpośrednio** używa systemowego DNS z Ustawienia WAN › DNS: serwerów dostawcy internetu, które WAN otrzymuje przez DHCP, albo wymienionych tam serwerów niestandardowych.
-   **Profil kierowany przez VPN** używa serwerów DNS tej sieci VPN, ustawianych na stronie VPN w sekcji Wychodzące VPN. Jego zapytania zawsze przechodzą przez tunel, więc nigdy nie trafiają do serwerów dostawcy, a gdy serwery VPN zawiodą, wyszukiwanie nazw kończy się niepowodzeniem zamiast trafić do innych serwerów.

**Niestandardowy** daje temu profilowi własną listę serwerów, której używa zamiast serwerów systemu i VPN. Profil kierowany przez VPN łączy się z nimi przez tunel.

-   **Metoda:** **Najszybszy** pyta wszystkie włączone serwery naraz i używa pierwszej odpowiedzi. **Po kolei** pyta jeden serwer naraz, od góry listy, przechodząc do następnego, gdy serwer zawiedzie lub minie jego limit czasu. **Losowo** pyta jeden serwer naraz, jak przy opcji Po kolei, w nowej losowej kolejności dla każdego zapytania.
-   **Serwery DNS:** Wybierz **Dodaj serwer DNS**, aby dodać serwery dostawcy, serwer DNSCrypt lub własny serwer. Przeciągnij serwer, aby zmienić jego miejsce na liście, lub wyłącz serwer, aby go zachować bez używania. Protokół, nazwa certyfikatu, ścieżka, przekaźniki i limit czasu każdego serwera działają jak w Ustawienia WAN › DNS.
-   **DNSSEC:** Czy router sprawdza podpisy odpowiedzi tego profilu i co robi, gdy sprawdzenie się nie powiedzie:

    -   **Nie sprawdzaj:** Odpowiedzi przechodzą bez sprawdzania. Urządzenia, które same sprawdzają DNSSEC, nadal otrzymują potrzebne im podpisy.
    -   **Sprawdzaj, nie blokuj:** Router sprawdza każdą odpowiedź. Odpowiedź, która nie przejdzie sprawdzenia, i tak dociera do urządzenia, ale bez oznaczenia, że została uwierzytelniona, a router zapisuje błąd w swoim dzienniku. Użyj tego trybu, aby sprawdzić, które domeny zablokowałby tryb „Wymuszaj”, zanim włączysz tryb „Wymuszaj”.
    -   **Wymuszaj:** Router sprawdza każdą odpowiedź i blokuje odpowiedź, która nie przejdzie sprawdzenia lub której nie może sprawdzić, więc urządzenie otrzymuje błąd zamiast adresu, który mógł zostać podrobiony. Domena z uszkodzonymi podpisami jest nieosiągalna, dopóki jej właściciel ich nie naprawi.

    Profil, który dziedziczy DNS z systemu, używa ustawienia DNSSEC listy systemu lub listy swojego VPN.`,
  '/profiles/blackout': `## Profile – Czasy wyłączenia

Okno wyłączenia blokuje dostęp WAN (internetowy) dla wszystkich urządzeń w tym profilu w określonym okresie czasu. Poza oknami wyłączenia obowiązują normalne reguły dostępu WAN profilu.

### Okno czasowe

Czas rozpoczęcia i zakończenia okresu wyłączenia. Dostęp WAN będzie zablokowany między tymi godzinami w wybrane dni. Czas zakończenia musi być późniejszy niż czas rozpoczęcia.

### Dni

Wybierz, w które dni tygodnia okno wyłączenia ma być aktywne.`,
  '/profiles/schedule': `### Harmonogram wyłączeń

Wyznaczone czasy, kiedy dostęp WAN (internetowy) jest zablokowany dla urządzeń w tym profilu. Poza tymi oknami obowiązują normalne reguły dostępu WAN profilu. Na przykład profil „Dzieci” może blokować dostęp WAN o 19:00 w dni szkolne i o 21:00 w weekendy, podczas gdy profil „Admin” zachowuje pełny dostęp 24/7.

Kliknij +, aby dodać okno, kliknij dwukrotnie istniejące okno, aby je edytować lub usunąć, albo przeciągnij jego uchwyty, aby zmienić jego rozmiar w miejscu.`,
  '/published-ports': `## Opublikowane porty

### Opublikowane porty

Udostępnij wybrane porty urządzenia z internetu. Ruch z internetu na określonym porcie zostanie przekierowany do wybranego urządzenia.

### Etykieta

Opisowa nazwa pomagająca zidentyfikować tę regułę, taka jak „Home Assistant” lub „Serwer Minecraft”.

### Urządzenie

Wybranemu urządzeniu zostanie przypisany stały adres IPv4, aby zapewnić, że reguła przekierowania portu zawsze dociera do zamierzonego urządzenia. Adresy IPv6 są zazwyczaj stabilne dzięki SLAAC.

### Port

Port lub zakres portów urządzenia do udostępnienia. Na przykład „443” dla pojedynczego portu lub „27015-27030” dla zakresu.

### Protokół

Wybierz TCP dla większości usług (web, SSH itp.), UDP dla gier lub VoIP albo oba, jeśli usługa tego wymaga.

### Źródło

Ogranicz, kto może się łączyć, określając adres IP lub zakres CIDR. Użyj „Dowolne”, aby zezwolić na połączenia z dowolnego miejsca w internecie.

### Punkty końcowe

Publiczne adresy, pod którymi ten port jest osiągalny. Punkty końcowe IPv4 używają NAT do przekierowywania ruchu, podczas gdy IPv6 otwiera zaporę bezpośrednio do urządzenia.`,
  '/published-ports/dialog': `## Opublikowane porty

Udostępnij wybrane porty urządzenia z internetu. Ruch z internetu na określonym porcie zostanie przekierowany do wybranego urządzenia.

### Etykieta

Opisowa nazwa pomagająca zidentyfikować tę regułę, taka jak „Home Assistant” lub „Serwer Minecraft”.

### Urządzenie

Urządzenie, do którego ma być przekierowywany ruch. Wybranemu urządzeniu zostanie przypisany stały adres IPv4, aby zapewnić, że reguła zawsze dociera do zamierzonego urządzenia.

### Port

Port lub zakres portów urządzenia do udostępnienia. Na przykład „443” dla pojedynczego portu lub „27015-27030” dla zakresu.

### Protokół

Wybierz TCP dla większości usług (web, SSH itp.), UDP dla gier lub VoIP albo oba, jeśli usługa tego wymaga.

### Źródło

Ogranicz, kto może się łączyć, określając adres IP lub zakres CIDR. Użyj „Dowolne”, aby zezwolić na połączenia z dowolnego miejsca w internecie.

### Wersja IP

Wybierz, na których wersjach IP publikować. IPv4 używa NAT do przekierowywania ruchu, podczas gdy IPv6 otwiera zaporę bezpośrednio do urządzenia. Ponieważ każde urządzenie samo wybiera swój adres IPv6, reguła IPv6 automatycznie podąża za bieżącym adresem urządzenia — router dostosowuje regułę, gdy urządzenie wybierze nowy adres lub ISP zmieni prefiks IPv6.

### Port zewnętrzny

Numer portu widoczny dla świata zewnętrznego. Użyj „Taki sam jak urządzenia”, aby pozostawić go identycznym, lub określ inny port dla dostępu zewnętrznego.`,
  '/wan/ipv4': `## WAN – IPv4

### Adres IP

-   **DHCP:** Twój ISP automatycznie przypisuje adres IP Twojemu routerowi. Jest to najczęstsza konfiguracja.
-   **PPPoE:** Używany przez niektórych dostawców DSL. Wymaga nazwy użytkownika i hasła od Twojego ISP.
-   **Static:** Ręcznie skonfiguruj stały adres IP. Używaj tylko, jeśli Twój ISP przypisał Ci statyczny adres IP.`,
  '/wan/ipv6': `## WAN – IPv6

### Adres IP

-   **SLAAC:** Automatyczna konfiguracja IPv6. Najczęstsza opcja, jeśli Twój ISP obsługuje IPv6.
-   **DHCPv6:** ISP przypisuje adres IPv6 za pośrednictwem DHCP. Użyj, jeśli SLAAC nie działa z Twoim ISP.
-   **Static:** Ręcznie skonfiguruj stały adres IPv6 przypisany przez Twojego ISP.
-   **6RD:** Tuneluje IPv6 przez połączenie IPv4. Wymaga szczegółów konfiguracji od Twojego ISP.
-   **Wyłączone:** Wyłącza IPv6 na interfejsie WAN.

### Prefiks IPv6

Dla SLAAC i DHCPv6 prefiks określa żądaną długość prefiksu dla delegacji prefiksu (np. /48, /56, /64). Pozostaw puste, aby Twój ISP zdecydował automatycznie.

### DNS

DNS (system nazw domen) tłumaczy nazwy domen na adresy IP.

-   **Pobierz od ISP:** Użyj serwerów DNS dostarczanych automatycznie przez Twojego ISP.
-   **Niestandardowe:** Określ własne serwery DNS. Obsługiwane są zarówno adresy IPv4, jak i IPv6.`,
  '/wan/mac-address': `## WAN – Adres MAC

### Adres MAC

Adres MAC identyfikuje Twój router wobec Twojego ISP. Niektórzy ISP blokują usługę do określonego adresu MAC.

-   **Router:** Użyj wbudowanego adresu MAC routera.
-   **Niestandardowy:** Sklonuj adres MAC poprzedniego urządzenia. Przydatne, jeśli Twój ISP zablokował usługę do adresu MAC Twojego starego routera lub modemu.`,
  '/wan/dns': `## WAN – DNS

### DNS

DNS (Domain Name System) tłumaczy nazwy domen na adresy IP.

-   **Pobierz od dostawcy (ISP):** Używaj serwerów DNS, które dostawca Internetu przekazuje automatycznie.
-   **Niestandardowy:** Używaj własnej listy serwerów DNS.

### Metoda

-   **Najszybszy:** Pytaj wszystkie włączone serwery naraz i użyj pierwszej odpowiedzi.
-   **Po kolei:** Pytaj jeden serwer naraz, od góry listy, przechodząc do następnego, gdy serwer zawiedzie lub minie jego limit czasu.
-   **Losowo:** Pytaj jeden serwer naraz, jak przy opcji Po kolei, w nowej losowej kolejności dla każdego zapytania.

### Serwery DNS

Wybierz **Dodaj serwer DNS**, aby dodać serwery Cloudflare, Google, Quad9, OpenDNS, AdGuard DNS, DNS.SB, Control D, DNS4EU, Mullvad lub LibreDNS albo własny serwer. Przeciągnij serwer, aby zmienić jego miejsce na liście, lub wyłącz serwer, aby go zachować bez używania.

-   **Protokół:** DNS **bez szyfrowania** nie jest szyfrowany. **DoT** (DNS over TLS) i **DoH** (DNS over HTTPS) szyfrują każde zapytanie, więc nikt po drodze nie może go odczytać ani zmienić. Zmiana protokołu serwera dostawcy przełącza go na serwer tego dostawcy dla nowego protokołu.
-   **DNSCrypt:** Szyfruje i podpisuje każde zapytanie własnymi kluczami serwera. Wybierz serwer z podpisanej publicznej listy DNSCrypt, dostarczanej z oprogramowaniem układowym, albo wklej stempel \`sdns://\` serwera.
-   **Przekaźniki:** Dla serwera DNSCrypt opcja **Wyłączone** pyta serwer bezpośrednio. **Automatyczne** wysyła każde zapytanie przez przekaźnik z listy przekaźników DNSCrypt, więc serwer nigdy nie widzi Twojego adresu. **Wybrane** używa tylko wybranych przez Ciebie przekaźników. Nie każdy serwer DNSCrypt przyjmuje zapytania przez przekaźniki.
-   **Nazwa certyfikatu:** Nazwa, którą musi zawierać certyfikat szyfrowanego serwera. Gdy pole jest puste, certyfikat musi zawierać adres serwera.
-   **Ścieżka:** Ścieżka zapytań DoH. Gdy pole jest puste, jest to \`/dns-query\`.
-   **Limit czasu (ms):** Jak długo czekać na serwer, zanim zostanie pominięty.

### DNSSEC

DNSSEC pozwala właścicielowi domeny podpisywać jej rekordy DNS, dzięki czemu router może sprawdzić, czy odpowiedź jest tą, którą opublikował właściciel. Wiele domen nie jest podpisanych, a ich odpowiedzi nigdy nie są blokowane.

-   **Nie sprawdzaj:** Odpowiedzi przechodzą bez sprawdzania. Urządzenia, które same sprawdzają DNSSEC, nadal otrzymują potrzebne im podpisy.
-   **Sprawdzaj, nie blokuj:** Router sprawdza każdą odpowiedź. Odpowiedź, która nie przejdzie sprawdzenia, i tak dociera do urządzenia, ale bez oznaczenia, że została uwierzytelniona, a router zapisuje błąd w swoim dzienniku. Użyj tego trybu, aby sprawdzić, które domeny zablokowałby tryb „Wymuszaj”, zanim włączysz tryb „Wymuszaj”.
-   **Wymuszaj:** Router sprawdza każdą odpowiedź i blokuje odpowiedź, która nie przejdzie sprawdzenia lub której nie może sprawdzić, więc urządzenie otrzymuje błąd zamiast adresu, który mógł zostać podrobiony. Domena z uszkodzonymi podpisami jest nieosiągalna, dopóki jej właściciel ich nie naprawi.

Sprawdzanie zaczyna się, gdy zegar routera zostanie zsynchronizowany, ponieważ podpisy są ważne tylko między określonymi datami. Sprawdzanie pyta też serwery o klucze domeny, więc pierwsze zapytanie o podpisaną domenę trwa nieco dłużej. Serwer, który usuwa rekordy DNSSEC, sprawia, że w trybie „Wymuszaj” każde zapytanie kończy się błędem, także dla niepodpisanych domen, ponieważ router nie może wtedy wykazać, że domena nie jest podpisana. Urządzenie, które prosi o niesprawdzone odpowiedzi, na co DNSSEC pozwala, otrzymuje je w każdym trybie.`,
  '/wan/dynamic-dns': `## WAN – Dynamiczny DNS

### Dynamiczny DNS

DDNS mapuje Twój zmieniający się adres IP na stałą nazwę domeny, umożliwiając zdalny dostęp do Twojej sieci bez znajomości bieżącego adresu IP.

Wymaga konta u obsługiwanego dostawcy. Wprowadź dane uwierzytelniające i nazwę hosta od swojego dostawcy DDNS.`,
  '/settings/activity': `## Ustawienia – Aktywność

Wyświetl ostatnie próby logowania i zdarzenia bezpieczeństwa. Monitoruj podejrzaną aktywność i usuwaj stare wpisy w razie potrzeby.`,
  '/settings/advanced': `## Ustawienia – Logi

Zaawansowane opcje dla zaawansowanych użytkowników. LuCI zapewnia bezpośredni dostęp do konfiguracji OpenWRT. Diagnostyka wsparcia pomaga rozwiązywać problemy. Przywracanie ustawień fabrycznych przywraca ustawienia domyślne.`,
  '/settings/backup': `## Ustawienia – Kopia zapasowa

### Utwórz kopię zapasową

Pobierz kopię zapasową wszystkich ustawień routera, w tym profili bezpieczeństwa, konfiguracji WiFi, certyfikatów SSL i preferencji systemowych. Kopia zapasowa jest szyfrowana hasłem administratora. Przechowuj plik kopii zapasowej w bezpiecznym miejscu.

### Przywróć kopię zapasową

Prześlij wcześniej utworzony plik kopii zapasowej, aby przywrócić wszystkie ustawienia. Wprowadź hasło administratora obowiązujące w chwili utworzenia kopii zapasowej. Router uruchomi się ponownie po przywróceniu, a wszystkie bieżące ustawienia zostaną nadpisane.`,
  '/settings/general': `## Ustawienia – Ogólne

<details><summary>Preferencje</summary> Ogólne preferencje dotyczące interfejsu użytkownika i zachowania routera.<h3>Motyw</h3>Wybierz motyw ciemny lub jasny albo zachowaj ustawienia systemowe zastosowane do interfejsu.<h3>Język</h3>Skonfiguruj preferowany język interfejsu użytkownika routera. To ustawienie wpływa na język wyświetlany dla wszystkich menu, opcji i innych elementów tekstowych w interfejsie internetowym routera.<h3>Strefa czasowa</h3>Ustaw lokalną strefę czasową dla routera. Wpływa to na zaplanowane zdarzenia, takie jak okna wyłączenia WAN i harmonogramy wyłączeń WiFi. </details> <details><summary>Dostęp zdalny</summary> Umożliwia zdalny dostęp do zarządzania ustawieniami i konfiguracjami routera spoza sieci lokalnej.<ul><li><b>Gdy za NAT</b> (translacja adresów sieciowych): Zezwala na zdalny dostęp tylko wtedy, gdy router jest częścią sieci prywatnej korzystającej z NAT. NAT jest powszechnie używany w sieciach domowych i małych firm, gdzie wiele urządzeń współdzieli jeden publiczny adres IP.</li><li><b>Nigdy:</b> Całkowicie wyłącza zdalny dostęp. Odpowiednie dla środowisk, w których bezpieczeństwo jest najważniejsze, takich jak wysoce wrażliwe lub izolowane sieci.</li><li><b>Zawsze:</b> Włącza zdalny dostęp przez cały czas. Idealne dla środowisk, w których konieczne jest ciągłe zdalne zarządzanie, takich jak sieć firmowa, gdzie administratorzy IT muszą utrzymywać stały dostęp do routera w celu monitorowania i aktualizacji.</li></ul></details><details><summary>Bezpieczeństwo</summary> Pobierz certyfikat Root CA, aby zaufać połączeniom HTTPS z dodatkowych urządzeń. Zainstalowanie tego certyfikatu pozwala przeglądarkom i aplikacjom zweryfikować tożsamość routera bez ostrzeżeń bezpieczeństwa. </details> <details><summary>Aktualizacje</summary> Gdy dostępna jest aktualizacja, na górze tej strony pojawi się baner. Możesz wyświetlić informacje o wydaniu przed aktualizacją. Router będzie miał krótki przestój podczas procesu aktualizacji.</details>`,
  '/settings/logs': `## Ustawienia – Logi

Logi rejestrują zdarzenia systemowe i pomagają diagnozować problemy. Przydatne do rozwiązywania problemów i zapytań do wsparcia.`,
  '/settings/password': `## Ustawienia – Hasło

Zmienia hasło administratora routera. Zwiększa bezpieczeństwo poprzez ochronę ustawień routera, zapobiegając nieautoryzowanemu dostępowi. Ustaw silne, unikalne hasło.`,
  '/settings/ssh-keys': `## Ustawienia – Klucze SSH

Klucze SSH umożliwiają bezpieczne uwierzytelnianie bez hasła do Twojego routera. Dodaj klucze publiczne użytkowników, którzy potrzebują dostępu SSH.`,
  '/settings/ssh-keys/dialog': `## Ustawienia – Klucze SSH

Klucze SSH umożliwiają bezpieczne uwierzytelnianie bez hasła do Twojego routera. Dodaj klucz publiczny użytkownika, który potrzebuje dostępu SSH.

### Klucz publiczny

Wklej pełny ciąg klucza publicznego, w tym prefiks algorytmu i dane klucza. Obsługiwane formaty to ssh-ed25519, ssh-rsa oraz ecdsa-sha2-nistp256/384/521.`,
  '/wifi/blackout-schedule': `## Wi-Fi – Harmonogram wyłączeń

Określa wyznaczone czasy, kiedy WiFi będzie wyłączone, uniemożliwiając jakimkolwiek urządzeniom łączenie się z nim. Funkcja ta jest często używana do ograniczania dostępu do internetu w określonych okresach w różnych celach, takich jak redukowanie rozproszeń, egzekwowanie rutyny pory snu lub zwiększanie bezpieczeństwa sieci w godzinach poza pracą.

**Kliknij dwukrotnie istniejące interwały, aby je edytować lub usunąć**

Przeciągnij istniejące interwały, aby edytować je w miejscu.`,
  '/wifi/blackout-schedule/dialog': `## Wi-Fi – Harmonogram wyłączeń

Okno wyłączenia dezaktywuje WiFi w określonym okresie czasu, uniemożliwiając jakimkolwiek urządzeniom łączenie się. Przydatne do redukowania rozproszeń, egzekwowania rutyny pory snu lub zwiększania bezpieczeństwa sieci w godzinach poza pracą.

### Okno czasowe

Czas rozpoczęcia i zakończenia okresu wyłączenia. WiFi będzie wyłączone między tymi godzinami w wybrane dni. Czas zakończenia musi być późniejszy niż czas rozpoczęcia.

### Dni

Wybierz, w które dni tygodnia okno wyłączenia ma być aktywne.`,
  '/wifi/passwords': `## Wi-Fi – Hasła

Zarządzaj hasłami sieci bezprzewodowej. Każde hasło łączy z tą samą siecią Wi-Fi, której nazwę ustawia się w Wi-Fi › Ustawienia. Hasło, którym łączy się urządzenie, decyduje o jego profilu bezpieczeństwa.

### Profil bezpieczeństwa

Kontroluje, do czego podłączone urządzenie może mieć dostęp w sieci. Przypisz profil bezpieczeństwa, aby ograniczyć lub przyznać dostęp do określonych zasobów.`,
  '/wifi/passwords/dialog': `## Wi-Fi – Hasła

Każde hasło łączy z tą samą siecią Wi-Fi, której nazwę ustawia się w Wi-Fi › Ustawienia. Hasło, którym łączy się urządzenie, decyduje o jego profilu bezpieczeństwa.

### Etykieta

Opisowa nazwa tego hasła, taka jak „Dom” lub „Sieć dla gości”. Pojawia się tylko w tym interfejsie; urządzenia nigdy jej nie widzą.

### Hasło

Hasło, którego urządzenia będą używać do łączenia się. Musi mieć co najmniej 8 znaków. Użyj przycisku generowania, aby utworzyć silne losowe hasło. Zmiana hasła może na krótko rozłączyć wszystkie urządzenia Wi-Fi. Urządzenia używające starego hasła muszą połączyć się ponownie przy użyciu nowego.

### Profil bezpieczeństwa

Kontroluje, do czego podłączone urządzenie może mieć dostęp w sieci. Przypisz profil bezpieczeństwa, aby ograniczyć lub przyznać dostęp do określonych zasobów.`,
  '/wifi/settings': `## Wi-Fi – Ustawienia

### Kraj

Kraj, którego przepisy dotyczące Wi-Fi obowiązują router. Decyduje o tym, jakich kanałów może używać każde pasmo i jaka moc nadawania jest dozwolona. Do czasu wybrania kraju router działa w ostrożnym podzbiorze obowiązującym na całym świecie: kanały 1–11 w paśmie 2,4 GHz i kanały 36–48 w paśmie 5 GHz z obniżoną mocą. Zmiana kraju przywraca wybór kanałów na Auto i zmniejsza szerokość kanału powyżej 80 MHz do 80 MHz. Wybierz kraj, w którym router fizycznie się znajduje.

### Włącz Wi-Fi

Włącz lub wyłącz radio bezprzewodowe. Po wyłączeniu żadne urządzenie nie może połączyć się przez Wi-Fi.

### SSID

SSID (identyfikator zestawu usług) to nazwa Twojej sieci WiFi. Identyfikuje Twoją sieć wobec urządzeń, umożliwiając im znalezienie i połączenie się z siecią.

### Rozgłaszanie

Rozgłaszanie SSID sprawia, że sieć jest wykrywalna przez urządzenia poszukujące połączeń bezprzewodowych. Wyłączenie rozgłaszania ukrywa sieć przed przypadkowymi użytkownikami, dodając warstwę bezpieczeństwa.

### Pasmo częstotliwości

Pasmo częstotliwości, na którym działa Twoje WiFi. 2,4 GHz oferuje lepszy zasięg, podczas gdy 5 GHz oferuje wyższe prędkości. Wybierz „Oba”, aby włączyć działanie dwupasmowe.

### Rozgłaszaj osobno

Podczas korzystania z obu pasm częstotliwości ta opcja tworzy osobne SSID dla 2,4 GHz i 5 GHz (np. „MojaSieć” i „MojaSieć-5G”). Przydatne, jeśli chcesz jawnie kontrolować, z którym pasmem łączy się urządzenie.

### Kanały

Konkretne kanały w obrębie każdego pasma częstotliwości. Wybierz „Auto”, aby router wybrał najlepszy kanał, lub wybierz konkretny kanał, aby uniknąć zakłóceń od sąsiednich sieci. „Auto” pomija kanały z wykrywaniem radaru (DFS). Możesz wybrać taki kanał ręcznie, ale wtedy sieć 5 GHz pojawia się dopiero po minucie lub dłużej przy każdym uruchomieniu routera, gdy nasłuchuje on radaru.

### Szerokość kanału

Jaką część pasma zajmuje każda sieć. Szersze kanały są szybsze, ale nakładają się na więcej sąsiednich sieci i mają nieco mniejszy zasięg. Każda lista pokazuje szerokości, których wybrany kanał może używać w wybranym kraju. W paśmie 2,4 GHz sieć 40 MHz startuje zamiast tego z szerokością 20 MHz, jeśli nakłada się na nią sąsiednia sieć.`,
}

export default HELP_PL
