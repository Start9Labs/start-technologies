// prettier-ignore
/** German help content (lazy-loaded on language switch). */
const HELP_DE: Record<string, string> = {
  '/devices': `## Geräte

Alle Geräte in Ihrem Netzwerk anzeigen und verwalten. Online-Geräte sind derzeit verbunden, Offline-Geräte waren zuvor verbunden, sind aber aktuell nicht aktiv.

### Name

Der Hostname des Geräts oder ein benutzerdefinierter Name, den Sie vergeben haben. Klicken Sie, um Details anzuzeigen und das Gerät zu konfigurieren.

### Verbindung

Wie das Gerät mit Ihrem Netzwerk verbunden ist (Ethernet, Wi-Fi oder ein eingehendes VPN).

### MAC-Adresse

Die eindeutige Hardware-Kennung der Netzwerkschnittstelle des Geräts.

### IP-Adresse

Die dem Gerät zugewiesenen IPv4- und IPv6-Adressen. Ein über ein eingehendes VPN verbundener Client zeigt die Adresse, die das VPN ihm zugewiesen hat, im eigenen Subnetz des VPN, sofern die Client-Liste des VPN ihn nicht als „Alte Adresse“ markiert.

### Daten & Geschwindigkeit

Bandbreitennutzung und aktuelle Übertragungsgeschwindigkeiten. Nützlich, um Geräte mit hohem Netzwerkverbrauch zu identifizieren.`,
  '/devices/device': `## Geräte

Geräteinformationen anzeigen und Einstellungen konfigurieren.

### Übersicht

Zeigt den aktuellen Status des Geräts, den Verbindungstyp, das Sicherheitsprofil und die IP-Adressen an. Ein Schloss-Symbol kennzeichnet eine reservierte IPv4-Adresse.

### Datennutzung

Zeigt die bisherige Netzwerknutzung dieses Geräts an. Verwenden Sie das Dropdown-Menü, um verschiedene Zeiträume anzuzeigen. Der Download wird in Blau, der Upload in Grün dargestellt.

### Name

Vergeben Sie einen benutzerdefinierten Namen, um dieses Gerät einfach zu identifizieren. Bleibt das Feld leer, wird der Hostname des Geräts verwendet. Der Platzhalter zeigt an, welcher Name standardmäßig verwendet wird.

### Reservierte IP

Reservieren Sie eine IP-Adresse, um eine feste IPv4-Adresse zuzuweisen, die sich zwischen Neustarts nicht ändert. Nützlich für Server, Drucker, NAS-Geräte oder alles, was Sie über eine gleichbleibende IP-Adresse erreichen müssen. IPv6-Adressen können nicht reserviert werden: Jedes Gerät wählt seine IPv6-Adresse selbst, der Router hat darauf keinen Einfluss.

### Berechtigungen

**Automatische Portweiterleitung erlauben**: Erlaubt diesem Gerät, eigene Portweiterleitungen über UPnP/PCP zu öffnen und zu erneuern (genutzt von StartOS-Servern, Spielkonsolen und Ähnlichem). Standardmäßig aus; aktive Weiterleitungen erscheinen auf der Seite „Veröffentlichte Ports“.

**DNS-Einträge veröffentlichen erlauben**: Erlaubt diesem Gerät, DNS-Namen für sich selbst im Router zu veröffentlichen, sodass jedes Gerät in Ihrem Netzwerk sie auflösen kann (von StartOS-Servern für private Domains genutzt). Standardmäßig aus; veröffentlichte Namen erscheinen unterhalb der Einstellungen.

**IPv6-Router-Advertisements erlauben**: Erlaubt diesem Gerät, Ihren anderen Geräten IPv6-Routen anzukündigen (erforderlich für Thread-Border-Router wie Apple TV, HomePod oder Home Assistant). Standardmäßig aus.

### Entfernen

Entfernt ein Offline-Gerät aus Ihrer Geräteliste. Alle benutzerdefinierten Namen oder reservierten IP-Einstellungen gehen dabei verloren. Verbindet sich das Gerät erneut, erscheint es als neues Gerät.`,
  '/ethernet': `## Ethernet

Jeder Port weist den daran angeschlossenen Geräten ein Sicherheitsprofil zu oder überlässt diese Wahl einem Managed Switch.

### Port

Der physische Port: ein Ethernet-Port (z. B. eth0, eth1) oder ein USB-Port mit einem USB-Ethernet-Adapter (z. B. usb_eth0). Ein USB-Port erscheint, sobald zum ersten Mal ein Netzwerkgerät daran angeschlossen wird, und behält sein Profil, auch wenn nichts angeschlossen ist. Jeder Anschluss eines USB-Hubs ist ein eigener USB-Port.

**WAN** kennzeichnet den Port, der mit Ihrem Modem oder dem vorgelagerten Netzwerk verbunden ist. Er hat kein Sicherheitsprofil. Es kann jeweils nur ein Port WAN sein, und es muss ein Ethernet-Port sein.

**Nicht verbunden** kennzeichnet einen USB-Port, an dem kein Adapter angeschlossen ist. Entfernen Sie ihn mit der Papierkorb-Schaltfläche; er erscheint wieder im Admin-Profil, sobald erneut ein Adapter daran angeschlossen wird.

### Sicherheitsprofil

Das Sicherheitsprofil, dem die an den Port angeschlossenen Geräte beitreten. Eine Änderung trennt den Port kurz, und die meisten seiner Geräte verbinden sich innerhalb weniger Sekunden im neuen Profil wieder. **Profile verwalten** öffnet die Profilseite, um Profile hinzuzufügen oder zu bearbeiten.

### Delegieren

Überlässt die Wahl des Profils einem Managed Switch, der an den Port angeschlossen ist. Der Port überträgt jedes Sicherheitsprofil als getaggtes VLAN, und die Einstellungen des Switches entscheiden, zu welchem Profil jeder seiner Ports gehört. Wer sich am Switch anmelden kann, erreicht daher jedes Profil. Datenverkehr, der ohne VLAN-Tag am Port ankommt, erhält keinen Zugang. Für USB-Ports nicht verfügbar.

Ein delegierter Port zeigt **Managed Switch** an, und seine Schaltfläche **VLAN-IDs** listet die VLAN-ID jedes Profils auf. Richten Sie den Switch mit diesen IDs ein.

### WAN-Port ändern

Verlegt WAN auf einen anderen Ethernet-Port. Dies unterbricht Ihre Internetverbindung und startet das Netzwerk kurz neu. Schließen Sie Ihr Modem an den neuen WAN-Port an, bevor Sie bestätigen.`,
  '/ethernet/dialog': `## WAN-Port ändern

Wählen Sie einen neuen Ethernet-Port, der als WAN-Verbindung (Internet) dienen soll. Der aktuelle WAN-Port ist vorausgewählt.

Das Ändern des WAN-Ports unterbricht sofort Ihre Internetverbindung und startet das Netzwerk kurz neu. Stellen Sie sicher, dass Ihr Modem oder das vorgelagerte Netzwerkkabel mit dem neuen Port verbunden ist, bevor Sie bestätigen.`,
  '/inbound': `## Eingehende VPNs

VPN-Server sind Software-Anwendungen, die sicheren und verschlüsselten Zugriff auf interne Netzwerkressourcen bereitstellen und es Clients ermöglichen, eine eingehende Verbindung zum Netzwerk sicher über das Internet von überall auf der Welt herzustellen.

### Sicherheitsprofil

Zeigt die für das Gerät festgelegten Zugriffsberechtigungen an. Verwaltet und steuert, worauf das Gerät im Netzwerk über ein Sicherheitsprofil oder einen Zeitplan zugreifen kann.

### Port

Der Netzwerk-Port, auf dem der VPN-Server auf eingehende Verbindungen wartet.

### Subnetz

Das /24, das der Router den Client-Adressen dieses VPN zugewiesen hat, oben aus dem Netzwerkblock genommen. Es lässt sich nicht ändern, da die Konfiguration jedes Clients es verwendet. Ein VPN, das erstellt wurde, bevor jedes VPN ein eigenes Subnetz hatte, erhält eines, sobald sein erster Client hinzugefügt oder neu ausgestellt wird.`,
  '/inbound/dialog': `## Eingehende VPNs

### Bezeichnung

Ein klarer und aussagekräftiger Name für den VPN-Server, etwa „Büro-VPN-Server“ oder „Heim-VPN-Server“, um ihn von anderen VPN-Verbindungen zu unterscheiden.

### Endpunkt

Die IP-Adresse oder der Domänenname, unter dem der VPN-Server von Clients erreichbar ist, die sich über das Internet verbinden.

### Sicherheitsprofil

Der anfängliche Satz an Zugriffsrechten und Einschränkungen, der Clients zugewiesen wird, wenn sie sich mit dem VPN-Server verbinden. Wählen Sie ein zuvor erstelltes Profil oder einen Zeitplan, oder erstellen Sie ein neues. Das Profil steht nach dem Erstellen des Servers fest; um ein VPN in ein anderes Profil zu verschieben, löschen Sie es und fügen Sie ein neues hinzu.

### Port

Der Netzwerk-Port, auf dem der VPN-Server auf eingehende Verbindungen wartet. Der gebräuchliche Port für WireGuard ist 51820.`,
  '/inbound/client': `## Eingehende VPNs

Client-Geräte für diesen VPN-Server verwalten.

### Name

Ein gewählter Name, um den Zweck des Client-Geräts einfach zu identifizieren.

### IP-Adresse

Die Adresse des Client-Geräts im VPN. Mit „Alte Adresse“ markierte Geräte wurden hinzugefügt, bevor das VPN ein eigenes Subnetz hatte, und verwenden eine Adresse aus dem Netzwerk des Profils. Stellen Sie die Konfiguration jedes solchen Geräts neu aus, das das VPN zu Hause nutzt: Bis dahin kann es die Verbindung zu Geräten in Ihrem Netzwerk verlieren. „Konfiguration neu ausstellen“ verschiebt es in das Subnetz des VPN; das Gerät benötigt dann seine neue Konfiguration.

### Routing

Zeigt den Routing-Modus des Client-Datenverkehrs an. „Gesamter Datenverkehr“ leitet den gesamten Internetverkehr durch den VPN-Tunnel. „Nur LAN“ leitet nur den lokalen Netzwerkverkehr durch den Tunnel. Um ihn zu ändern, löschen Sie den Client und fügen Sie ihn mit dem gewünschten Routing erneut hinzu.`,
  '/inbound/client/dialog-add': `## Eingehende VPNs

### Bezeichnung

Ein klarer und aussagekräftiger Name für das Client-Gerät, etwa „Johns Laptop“ oder „Büro-Telefon“, um es von anderen Geräten zu unterscheiden.

### IP-Adresse

Die Adresse des Client-Geräts im eigenen Subnetz des VPN. Die nächste freie Adresse wird vorgeschlagen.

### Öffentlicher Schlüssel

Der öffentliche WireGuard-Schlüssel für das Client-Gerät. Bleibt das Feld leer, wird automatisch ein Schlüsselpaar generiert. Geben Sie einen vorhandenen öffentlichen Schlüssel ein, wenn das Client-Gerät bereits einen konfiguriert hat.

### Gesamten Datenverkehr durch den Tunnel leiten

Wenn aktiviert, wird der gesamte Internetverkehr des Clients durch den VPN-Tunnel geleitet. Wenn deaktiviert (Standard), läuft nur der für das lokale Netzwerk bestimmte Datenverkehr durch den Tunnel, und der Client nutzt für alles andere seine eigene Internetverbindung.`,
  '/inbound/client/dialog-config': `## Client-Konfiguration

Die WireGuard-Konfiguration für dieses Client-Gerät. Verwenden Sie sie, um die VPN-Verbindung auf dem Client einzurichten.

### Datei

Zeigt die Konfiguration als Text an. Verwenden Sie die Schaltfläche zum Kopieren, um sie in Ihre Zwischenablage zu kopieren, oder die Schaltfläche zum Herunterladen, um sie als <code>wireguard.conf</code> -Datei zu speichern, die sich direkt in die WireGuard-App importieren lässt.

### QR

Zeigt die Konfiguration als QR-Code an, wenn der Router den privaten Schlüssel des Geräts erzeugt hat. Scannen Sie ihn mit der mobilen WireGuard-App, um das Client-Gerät ohne manuelle Eingabe zu konfigurieren.`,
  '/inbound/client/dialog-rename': `## Client umbenennen

### Name

Geben Sie einen neuen Namen für dieses VPN-Client-Gerät ein. Verwenden Sie etwas Aussagekräftiges, etwa „Johns Laptop“ oder „Büro-Telefon“, um das Gerät in Ihrer Client-Liste einfach zu identifizieren.`,
  '/lan/ipv4': `## LAN – IPv4

### Netzwerkblock

Der private /16-IP-Block für Ihr Netzwerk. Jedes Sicherheitsprofil erhält sein eigenes /24-Subnetz innerhalb dieses Blocks, und jedes eingehende VPN ein weiteres /24 vom oberen Ende des Blocks für seine Clients. Der Block fasst bis zu 256 Subnetze mit jeweils 254 Geräten.

### Router-IP

Die LAN-IP des Routers ist das Gateway des Subnetzes des Admin-Sicherheitsprofils. Der Netzwerkblock bestimmt die ersten beiden Oktette und das Subnetz-Feld des Admin-Profils das dritte. Das letzte Oktett bleibt unverändert.`,
  '/lan/ipv6': `## LAN – IPv6

### IPv6

Wenn aktiviert, erhalten Geräte in Ihrem Netzwerk IPv6-Adressen über SLAAC (Stateless Address Autoconfiguration). Dies ist die Standardmethode für die IPv6-Adresszuweisung.

IPv6 ermöglicht es, dass Ihre Geräte ohne NAT direkt aus dem Internet erreichbar sind, was nützlich ist, um Dienste zu hosten oder für Peer-to-Peer-Anwendungen.

### Präfixlänge

Die Präfixlänge bestimmt die Größe des IPv6-Adressraums Ihres LAN. Wählen Sie einen Wert von /48 bis /64, der nicht kürzer als das von Ihrem Anbieter delegierte Präfix ist. Die Zusammenfassung zeigt diese Größe als **Delegiertes Präfix** (**Keine**, wenn kein Präfix delegiert wurde).

Bei einer /56-Delegation können Sie beispielsweise /56, /60 oder /64 für Ihr LAN verwenden; bei einer /64-Delegation verwenden Sie /64. Für die meisten Heimnetzwerke wird ein /64-Präfix empfohlen.`,
  '/outbound': `## Ausgehende VPNs

Ausgehende VPNs leiten Ihren Internetverkehr durch verschlüsselte Tunnel zu entfernten Servern und verbessern so Privatsphäre und Sicherheit.

### Warum ausgehende VPNs verwenden?

-   Ihre IP-Adresse vor Websites und Diensten verbergen
-   Datenverkehr in nicht vertrauenswürdigen Netzwerken verschlüsseln
-   Auf geografisch eingeschränkte Inhalte zugreifen
-   Verfolgung durch den ISP verhindern

### VPN-Verkettung

Leiten Sie ein VPN durch ein anderes für zusätzliche Privatsphäre. Ihr Datenverkehr läuft über mehrere Server, wodurch es schwieriger wird, ihn bis zu Ihnen zurückzuverfolgen. Beachten Sie, dass die Verkettung die Latenz erhöht.

### Erste Schritte

Laden Sie eine WireGuard-Konfigurationsdatei von Ihrem VPN-Anbieter (Mullvad, ProtonVPN, IVPN usw.) hoch, um einen neuen VPN-Client zu erstellen.`,
  '/outbound/vpn': `## Ausgehende VPNs

<details><summary>Bezeichnung</summary> Ein einprägsamer Name zur Identifizierung dieser VPN-Verbindung. Verwenden Sie etwas Aussagekräftiges wie „Mullvad Schweden“ oder „Arbeits-VPN“. </details> <details><summary>Verbindet sich über</summary> Wie dieses VPN seinen eigenen VPN-Server erreicht:<ul><li><b>Internet:</b> Direkt über das Internet.</li><li><b>Ein weiteres VPN:</b> Durch den Tunnel des anderen VPN, für zusätzliche Privatsphäre. Ihr Datenverkehr wird mehrfach verschlüsselt, läuft über mehrere Server und gelangt dann vom Server dieses VPN ins Internet.</li></ul><b>Hinweis:</b> Das Verketten von VPNs erhöht die Latenz und kann die Geschwindigkeit verringern. </details> <details><summary>DNS</summary> Die DNS-Server, die die über dieses VPN gerouteten Profile verwenden, wenn sie ihr DNS vom System übernehmen. Ihre Anfragen laufen immer durch den Tunnel, und fallen diese Server aus, schlagen Namensauflösungen fehl, statt an andere Server zu gehen.<ul><li>Mindestens ein Server muss eingeschaltet sein.</li><li>Wenn Sie den letzten Server entfernen, tritt 1.1.1.1 von Cloudflare über DoT an seine Stelle, oder dessen IPv6-Adresse 2606:4700:4700::1111, wenn der Tunnel keine IPv4-Adresse hat.</li><li>Die Methode, die DNSSEC-Einstellung und die Einstellungen jedes Servers funktionieren wie in WAN-Einstellungen › DNS.</li></ul> </details> <details><summary>Verbindungspfad</summary> Zeigt die verschlüsselten Tunnel, durch die Ihr Datenverkehr auf dem Weg ins Internet läuft. Jeder Tunnel beginnt am Router und endet an seinem VPN-Server. Wenn dieses VPN über ein anderes verbindet, verläuft sein Tunnel innerhalb des anderen: Der Server jenes VPN öffnet den äußeren Tunnel und leitet den inneren an den Server dieses VPN weiter, wo Ihr Datenverkehr ins Internet gelangt.</details>`,
  '/outbound/dialog': `## Ausgehende VPNs

VPN-Clients stellen eine ausgehende Verbindung zu einem VPN-Server her und ermöglichen es Geräten, Daten so zu senden und zu empfangen, als wären sie direkt mit dem privaten Netzwerk verbunden. Verbirgt Ihre IP-Adresse, umgeht geografische Beschränkungen und schützt sensible Daten in öffentlichen Wi-Fi-Netzwerken.

### Bezeichnung

Ein klarer und aussagekräftiger Name für die VPN-Verbindung, etwa „Mullvad Schweden“ oder „Arbeits-VPN“, um sie einfach von anderen Verbindungen zu unterscheiden.

### WireGuard-Konfiguration

Fügen Sie die WireGuard-Konfiguration Ihres VPN-Anbieters ein oder ziehen Sie ihre **.conf**-Datei in den Dialog. Sie können die Konfiguration vor dem Hinzufügen des VPN bearbeiten. Die Konfiguration enthält die Serveradresse, die Schlüssel und die Verbindungseinstellungen, die zum Aufbau des Tunnels erforderlich sind. Die meisten Anbieter (Mullvad, ProtonVPN, IVPN usw.) bieten WireGuard-Konfigurationsdateien zum Download auf ihrer Website oder in ihrer App an.

Wenn die **AllowedIPs** der Konfiguration einen Teil des Internets auslassen, warnt der Dialog, dass Profile, die über dieses VPN geleitet werden, den Rest des Internets nicht erreichen. **Jede Adresse über dieses VPN erreichbar machen** setzt **AllowedIPs** auf \`0.0.0.0/0\` und \`::/0\` und behält nur die Adressfamilien, für die der Tunnel eine Adresse hat. Wenn Sie das Kästchen wieder abwählen, stellt der Dialog die ursprünglichen **AllowedIPs** wieder her.

### Verbindet sich über

Wie dieses VPN seinen eigenen VPN-Server erreicht: direkt über das Internet oder durch den Tunnel eines anderen VPN.

### DNS

Die DNS-Server, die die über dieses VPN gerouteten Profile verwenden, wenn sie ihr DNS vom System übernehmen. Ihre Anfragen laufen immer durch den Tunnel, und fallen diese Server aus, schlagen Namensauflösungen fehl, statt an andere Server zu gehen.

-   Die DNS-Server, die die \`DNS =\`-Zeile der Konfigurationsdatei nennt, füllen die Liste als unverschlüsselte DNS-Server. Sie können sie bearbeiten, Server hinzufügen und Server entfernen, wie in WAN-Einstellungen › DNS.
-   Die Methode und die Einstellungen jedes Servers funktionieren wie in WAN-Einstellungen › DNS.
-   **DNSSEC:** Ob der Router die Signaturen der Antworten dieser Server prüft und was er tut, wenn eine Prüfung fehlschlägt:

    -   **Nicht prüfen:** Antworten werden ungeprüft weitergegeben. Geräte, die DNSSEC selbst prüfen, erhalten weiterhin die Signaturen, die sie brauchen.
    -   **Prüfen, nicht blockieren:** Der Router prüft jede Antwort. Eine Antwort, die die Prüfung nicht besteht, erreicht das Gerät trotzdem, aber ohne die Kennzeichnung als authentifiziert, und der Router schreibt den Fehler in sein Protokoll. Mit diesem Modus finden Sie heraus, welche Domains „Erzwingen“ blockieren würde, bevor Sie „Erzwingen“ einschalten.
    -   **Erzwingen:** Der Router prüft jede Antwort und blockiert eine Antwort, die die Prüfung nicht besteht oder die er nicht prüfen kann. Das Gerät erhält dann einen Fehler statt einer möglicherweise gefälschten Adresse. Eine Domain mit fehlerhaften Signaturen ist nicht erreichbar, bis ihr Inhaber sie korrigiert.

    Die Prüfung beginnt, sobald die Uhr des Routers synchronisiert ist.
-   Nennt die Konfigurationsdatei keine, oder entfernen Sie den letzten Server, füllt 1.1.1.1 von Cloudflare über DoT die Liste, oder dessen IPv6-Adresse 2606:4700:4700::1111, wenn der Tunnel keine IPv4-Adresse hat.
-   **VPN hinzufügen** erfordert mindestens einen eingeschalteten Server.`,
  '/profiles': `## Profile

Sicherheitsprofile definieren Netzwerksegmente mit isolierten Berechtigungen. Jedes Profil steuert den Internetzugriff und die Kommunikation mit anderen Profilen in Ihrem lokalen Netzwerk.

### Name

Ein aussagekräftiger Name für das Sicherheitsprofil, etwa „Gast“ oder „IoT-Geräte“.

### DNS

Welche DNS-Server Geräte in diesem Profil verwenden – die des Systems („System“), die eigenen benutzerdefinierten Server des Profils („Benutzerdefiniert“) oder, beim Routing durch ein VPN, die des VPN („VPN“).

### Ausgehend

Wie der Datenverkehr von diesem Profil ins Internet gelangt – direkt („Direkt“) oder durch einen Ihrer VPN-Clients (nach Name angezeigt).

### LAN-Zugriff

Mit welchen anderen Profilen dieses Profil im lokalen Netzwerk kommunizieren kann – mit allen, nur mit dem eigenen oder einer gewählten Whitelist.

### WAN-Zugriff

Ob Geräte in diesem Profil Internetzugriff haben, optional eingeschränkt durch eine Whitelist oder Blacklist von IP-Adressen oder CIDR-Bereichen.`,
  '/profiles/dialog': `## Profile

Sicherheitsprofile definieren Netzwerksegmente mit isolierten Berechtigungen. Jedes Profil steuert den Internetzugriff und die Kommunikation mit anderen Profilen in Ihrem lokalen Netzwerk.

### Name

Ein aussagekräftiger Name für das Sicherheitsprofil, etwa „Gast“ oder „IoT-Geräte“.

### Subnetz

Das dritte Oktett des IPv4-Subnetzes dieses Profils, das seine Ethernet- und Wi-Fi-Geräte gemeinsam nutzen. Ein Wert von 2 erzeugt beispielsweise das Subnetz 192.168.2.0/24. Es darf weder das Subnetz eines anderen Profils noch eines sein, das für die Clients eines eingehenden VPN reserviert ist.

### Subnetz des eingehenden VPN

Wird angezeigt, wenn das Profil ein eingehendes VPN hat: das /24, aus dem seine VPN-Clients ihre Adressen erhalten. Der Router weist es zu, und es lässt sich nicht ändern, da die Konfiguration jedes Clients es verwendet.

### LAN-Zugriff

Steuert, mit welchen anderen Profilen dieses Profil im lokalen Netzwerk kommunizieren kann. Wählen Sie „Alle“ für vollen Zugriff, „Gleiches Profil“ für Isolierung oder „Whitelist“, um einzelne Profile auszuwählen.

### Neue Profile automatisch zur Whitelist hinzufügen

Wenn der LAN-Zugriff auf „Whitelist“ gesetzt ist, gewährt das Aktivieren dieser Option auch Zugriff auf alle künftig erstellten Profile – nützlich für Admin-Profile, die alle Netzwerksegmente erreichen sollen.

### Ausgehendes Routing

Wählen Sie, wie der Datenverkehr von diesem Profil ins Internet gelangt. Wählen Sie „Direkt“ für normalen Internetzugriff oder „VPN“, um den gesamten Datenverkehr des Profils durch einen Ihrer VPN-Clients zu leiten.

### WAN-Zugriff

Ob Geräte in diesem Profil Internetzugriff haben. Verwenden Sie „Whitelist“ oder „Blacklist“, um den Zugriff auf bestimmte IP-Adressen oder CIDR-Bereiche zu beschränken, oder „Keiner“, um das Internet vollständig zu blockieren.

### Sperrzeitplan

Festgelegte Zeiten, zu denen der WAN-Zugriff (Internet) für Geräte in diesem Profil blockiert wird. Außerhalb dieser Fenster gelten die normalen WAN-Zugriffsregeln des Profils. Ein „Kinder“-Profil könnte beispielsweise den WAN-Zugriff um 19 Uhr an Schultagen und um 21 Uhr am Wochenende blockieren, während ein „Admin“-Profil rund um die Uhr vollen Zugriff behält.

Dieser Abschnitt ist deaktiviert, wenn der WAN-Zugriff auf „Keiner“ gesetzt ist – das Internet ist bereits zu jeder Zeit blockiert, sodass es nichts zu planen gibt. Alle Fenster, die Sie konfiguriert haben, bleiben erhalten und werden wieder wirksam, wenn Sie den WAN-Zugriff erneut aktivieren.

### DNS

**Vom System übernehmen** verwendet das Erste, was davon zutrifft:

-   **Ein Profil, das direkt geroutet wird,** verwendet das DNS des Systems aus WAN-Einstellungen › DNS: die Server Ihres ISP, die das WAN per DHCP erhält, oder die dort aufgeführten benutzerdefinierten Server.
-   **Ein Profil, das über ein VPN geroutet wird,** verwendet die DNS-Server des VPN, die auf der Seite des VPN unter Ausgehende VPNs festgelegt werden. Seine Anfragen laufen immer durch den Tunnel und erreichen die Server Ihres ISP daher nie, und fallen die Server des VPN aus, schlagen Namensauflösungen fehl, statt an andere Server zu gehen.

**Benutzerdefiniert** gibt diesem Profil eine eigene Serverliste, die es anstelle der Server des Systems und des VPN verwendet. Ein Profil, das über ein VPN geroutet wird, erreicht sie durch den Tunnel.

-   **Methode:** **Am schnellsten** fragt alle aktivierten Server gleichzeitig und verwendet die erste Antwort. **Der Reihe nach** fragt einen Server nach dem anderen, oben in der Liste beginnend, und wechselt zum nächsten Server, wenn ein Server ausfällt oder sein Zeitlimit abläuft. **Zufällig** fragt einen Server nach dem anderen, wie bei „Der Reihe nach“, aber für jede Anfrage in einer neuen zufälligen Reihenfolge.
-   **DNS-Server:** Wählen Sie **DNS-Server hinzufügen**, um die Server eines Anbieters, einen DNSCrypt-Server oder einen eigenen Server hinzuzufügen. Ziehen Sie einen Server, um seine Position in der Liste zu ändern, oder schalten Sie einen Server aus, um ihn zu behalten, ohne ihn zu verwenden. Protokoll, Zertifikatsname, Pfad, Relays und Zeitlimit jedes Servers funktionieren wie in WAN-Einstellungen › DNS.
-   **DNSSEC:** Ob der Router die Signaturen der Antworten dieses Profils prüft und was er tut, wenn die Prüfung fehlschlägt:

    -   **Nicht prüfen:** Antworten werden ungeprüft weitergegeben. Geräte, die DNSSEC selbst prüfen, erhalten weiterhin die Signaturen, die sie brauchen.
    -   **Prüfen, nicht blockieren:** Der Router prüft jede Antwort. Eine Antwort, die die Prüfung nicht besteht, erreicht das Gerät trotzdem, aber ohne die Kennzeichnung als authentifiziert, und der Router schreibt den Fehler in sein Protokoll. Mit diesem Modus finden Sie heraus, welche Domains „Erzwingen“ blockieren würde, bevor Sie „Erzwingen“ einschalten.
    -   **Erzwingen:** Der Router prüft jede Antwort und blockiert eine Antwort, die die Prüfung nicht besteht oder die er nicht prüfen kann. Das Gerät erhält dann einen Fehler statt einer möglicherweise gefälschten Adresse. Eine Domain mit fehlerhaften Signaturen ist nicht erreichbar, bis ihr Inhaber sie korrigiert.

    Ein Profil, das sein DNS vom System erbt, verwendet die DNSSEC-Einstellung der Liste des Systems oder der Liste seines VPNs.`,
  '/profiles/blackout': `## Profile – Sperrzeiten

Eine Sperrzeit blockiert während des angegebenen Zeitraums den WAN-Zugriff (Internet) für alle Geräte in diesem Profil. Außerhalb der Sperrzeiten gelten die normalen WAN-Zugriffsregeln des Profils.

### Zeitfenster

Die Start- und Endzeiten für die Sperrzeit. Der WAN-Zugriff wird zwischen diesen Zeiten an den ausgewählten Tagen blockiert. Die Endzeit muss später als die Startzeit sein.

### Tage

Wählen Sie aus, an welchen Wochentagen die Sperrzeit aktiv sein soll.`,
  '/profiles/schedule': `### Sperrzeitplan

Festgelegte Zeiten, zu denen der WAN-Zugriff (Internet) für Geräte in diesem Profil blockiert wird. Außerhalb dieser Fenster gelten die normalen WAN-Zugriffsregeln des Profils. Ein „Kinder“-Profil könnte beispielsweise den WAN-Zugriff um 19 Uhr an Schultagen und um 21 Uhr am Wochenende blockieren, während ein „Admin“-Profil rund um die Uhr vollen Zugriff behält.

Klicken Sie auf +, um ein Fenster hinzuzufügen, doppelklicken Sie auf ein vorhandenes Fenster, um es zu bearbeiten oder zu löschen, oder ziehen Sie an seinen Griffen, um seine Größe direkt anzupassen.`,
  '/published-ports': `## Veröffentlichte Ports

### Veröffentlichte Ports

Machen Sie ausgewählte Ports eines Geräts aus dem Internet erreichbar. Datenverkehr aus dem Internet am angegebenen Port wird an das ausgewählte Gerät weitergeleitet.

### Bezeichnung

Ein aussagekräftiger Name, der Ihnen hilft, diese Regel zu identifizieren, etwa „Home Assistant“ oder „Minecraft-Server“.

### Gerät

Dem ausgewählten Gerät wird eine stabile IPv4-Adresse zugewiesen, um sicherzustellen, dass die Portweiterleitungsregel stets das vorgesehene Gerät erreicht. IPv6-Adressen sind über SLAAC in der Regel stabil.

### Port

Der Port oder Portbereich am Gerät, der freigegeben werden soll. Beispielsweise „443“ für einen einzelnen Port oder „27015-27030“ für einen Bereich.

### Protokoll

Wählen Sie TCP für die meisten Dienste (Web, SSH usw.), UDP für Gaming oder VoIP, oder beides, falls der Dienst es erfordert.

### Quelle

Beschränken Sie, wer sich verbinden darf, indem Sie eine IP-Adresse oder einen CIDR-Bereich angeben. Verwenden Sie „Beliebig“, um Verbindungen von überall im Internet zu erlauben.

### Endpunkte

Die öffentlichen Adressen, unter denen dieser Port erreichbar ist. IPv4-Endpunkte verwenden NAT, um Datenverkehr weiterzuleiten, während IPv6 die Firewall direkt zum Gerät öffnet.`,
  '/published-ports/dialog': `## Veröffentlichte Ports

Machen Sie ausgewählte Ports eines Geräts aus dem Internet erreichbar. Datenverkehr aus dem Internet am angegebenen Port wird an das ausgewählte Gerät weitergeleitet.

### Bezeichnung

Ein aussagekräftiger Name, der Ihnen hilft, diese Regel zu identifizieren, etwa „Home Assistant“ oder „Minecraft-Server“.

### Gerät

Das Gerät, an das der Datenverkehr weitergeleitet werden soll. Dem ausgewählten Gerät wird eine stabile IPv4-Adresse zugewiesen, um sicherzustellen, dass die Regel stets das vorgesehene Gerät erreicht.

### Port

Der Port oder Portbereich am Gerät, der freigegeben werden soll. Beispielsweise „443“ für einen einzelnen Port oder „27015-27030“ für einen Bereich.

### Protokoll

Wählen Sie TCP für die meisten Dienste (Web, SSH usw.), UDP für Gaming oder VoIP, oder beides, falls der Dienst es erfordert.

### Quelle

Beschränken Sie, wer sich verbinden darf, indem Sie eine IP-Adresse oder einen CIDR-Bereich angeben. Verwenden Sie „Beliebig“, um Verbindungen von überall im Internet zu erlauben.

### IP-Version

Wählen Sie, über welche IP-Versionen veröffentlicht werden soll. IPv4 verwendet NAT, um Datenverkehr weiterzuleiten, während IPv6 die Firewall direkt zum Gerät öffnet. Da jedes Gerät seine IPv6-Adresse selbst wählt, folgt eine IPv6-Regel automatisch der aktuellen Adresse des Geräts — der Router passt die Regel an, wenn das Gerät eine neue Adresse wählt oder Ihr ISP das IPv6-Präfix wechselt.

### Externer Port

Die für die Außenwelt sichtbare Portnummer. Verwenden Sie „Wie am Gerät“, um sie identisch zu halten, oder geben Sie einen anderen Port für den externen Zugriff an.`,
  '/wan/ipv4': `## WAN – IPv4

### IP-Adresse

-   **DHCP:** Ihr ISP weist Ihrem Router automatisch eine IP-Adresse zu. Dies ist die gebräuchlichste Konfiguration.
-   **PPPoE:** Wird von einigen DSL-Anbietern verwendet. Erfordert einen Benutzernamen und ein Passwort von Ihrem ISP.
-   **Static:** Konfigurieren Sie manuell eine feste IP-Adresse. Nur verwenden, wenn Ihr ISP Ihnen eine statische IP zugewiesen hat.`,
  '/wan/ipv6': `## WAN – IPv6

### IP-Adresse

-   **SLAAC:** Automatische IPv6-Konfiguration. Die gebräuchlichste Option, wenn Ihr ISP IPv6 unterstützt.
-   **DHCPv6:** Der ISP weist die IPv6-Adresse über DHCP zu. Verwenden, wenn SLAAC bei Ihrem ISP nicht funktioniert.
-   **Static:** Konfigurieren Sie manuell eine feste, von Ihrem ISP zugewiesene IPv6-Adresse.
-   **6RD:** Tunnelt IPv6 über eine IPv4-Verbindung. Erfordert Konfigurationsdetails von Ihrem ISP.
-   **Deaktiviert:** Deaktiviert IPv6 auf der WAN-Schnittstelle.

### IPv6-Präfix

Bei SLAAC und DHCPv6 gibt das Präfix die angeforderte Präfixlänge für die Präfixdelegierung an (z. B. /48, /56, /64). Lassen Sie das Feld leer, damit Ihr ISP automatisch entscheidet.

### DNS

DNS (Domain Name System) übersetzt Domänennamen in IP-Adressen.

-   **Vom ISP beziehen:** Verwenden Sie die von Ihrem ISP automatisch bereitgestellten DNS-Server.
-   **Benutzerdefiniert:** Geben Sie Ihre eigenen DNS-Server an. Es werden sowohl IPv4- als auch IPv6-Adressen unterstützt.`,
  '/wan/mac-address': `## WAN – MAC-Adresse

### MAC-Adresse

Die MAC-Adresse identifiziert Ihren Router gegenüber Ihrem ISP. Manche ISPs binden den Dienst an eine bestimmte MAC-Adresse.

-   **Router:** Verwenden Sie die integrierte MAC-Adresse des Routers.
-   **Benutzerdefiniert:** Klonen Sie die MAC-Adresse eines früheren Geräts. Nützlich, wenn Ihr ISP den Dienst an die MAC-Adresse Ihres alten Routers oder Modems gebunden hat.`,
  '/wan/dns': `## WAN – DNS

### DNS

DNS (Domain Name System) übersetzt Domainnamen in IP-Adressen.

-   **Vom ISP beziehen:** DNS-Server verwenden, die Ihr ISP automatisch bereitstellt.
-   **Benutzerdefiniert:** Eine eigene Liste von DNS-Servern verwenden.

### Methode

-   **Am schnellsten:** Alle aktivierten Server gleichzeitig fragen und die erste Antwort verwenden.
-   **Der Reihe nach:** Einen Server nach dem anderen fragen, oben in der Liste beginnend, und zum nächsten Server wechseln, wenn ein Server ausfällt oder sein Zeitlimit abläuft.
-   **Zufällig:** Einen Server nach dem anderen fragen, wie bei „Der Reihe nach“, aber für jede Anfrage in einer neuen zufälligen Reihenfolge.

### DNS-Server

Wählen Sie **DNS-Server hinzufügen**, um die Server von Cloudflare, Google, Quad9, OpenDNS, AdGuard DNS, DNS.SB, Control D, DNS4EU, Mullvad oder LibreDNS oder einen eigenen Server hinzuzufügen. Ziehen Sie einen Server, um seine Position in der Liste zu ändern, oder schalten Sie einen Server aus, um ihn zu behalten, ohne ihn zu verwenden.

-   **Protokoll:** **Unverschlüsseltes** DNS ist nicht verschlüsselt. **DoT** (DNS over TLS) und **DoH** (DNS over HTTPS) verschlüsseln jede Anfrage, sodass andere auf dem Weg sie weder lesen noch verändern können. Wenn Sie das Protokoll eines Anbieter-Servers ändern, wechselt er zum Server dieses Anbieters für das neue Protokoll.
-   **DNSCrypt:** Verschlüsselt und signiert jede Anfrage mit den eigenen Schlüsseln des Servers. Wählen Sie einen Server aus der signierten öffentlichen DNSCrypt-Liste, die mit der Firmware ausgeliefert wird, oder fügen Sie den \`sdns://\`-Stempel eines Servers ein.
-   **Relays:** Bei einem DNSCrypt-Server fragt **Aus** den Server direkt. **Automatisch** sendet jede Anfrage über ein Relay aus der DNSCrypt-Relay-Liste, sodass der Server Ihre Adresse nie sieht. **Ausgewählt** verwendet nur die Relays, die Sie auswählen. Nicht jeder DNSCrypt-Server nimmt weitergeleitete Anfragen an.
-   **Zertifikatsname:** Der Name, den das Zertifikat eines verschlüsselten Servers tragen muss. Bleibt das Feld leer, muss das Zertifikat die Adresse des Servers tragen.
-   **Pfad:** Der DoH-Anfragepfad. Bleibt das Feld leer, ist es \`/dns-query\`.
-   **Zeitlimit (ms):** Wie lange auf den Server gewartet wird, bevor er aufgegeben wird.

### DNSSEC

Mit DNSSEC signiert der Inhaber einer Domain deren DNS-Einträge, sodass der Router prüfen kann, ob eine Antwort die ist, die der Inhaber veröffentlicht hat. Viele Domains sind nicht signiert, und ihre Antworten werden nie blockiert.

-   **Nicht prüfen:** Antworten werden ungeprüft weitergegeben. Geräte, die DNSSEC selbst prüfen, erhalten weiterhin die Signaturen, die sie brauchen.
-   **Prüfen, nicht blockieren:** Der Router prüft jede Antwort. Eine Antwort, die die Prüfung nicht besteht, erreicht das Gerät trotzdem, aber ohne die Kennzeichnung als authentifiziert, und der Router schreibt den Fehler in sein Protokoll. Mit diesem Modus finden Sie heraus, welche Domains „Erzwingen“ blockieren würde, bevor Sie „Erzwingen“ einschalten.
-   **Erzwingen:** Der Router prüft jede Antwort und blockiert eine Antwort, die die Prüfung nicht besteht oder die er nicht prüfen kann. Das Gerät erhält dann einen Fehler statt einer möglicherweise gefälschten Adresse. Eine Domain mit fehlerhaften Signaturen ist nicht erreichbar, bis ihr Inhaber sie korrigiert.

Die Prüfung beginnt, sobald die Uhr des Routers synchronisiert ist, weil Signaturen nur zwischen festgelegten Daten gültig sind. Für die Prüfung fragt der Router die Server auch nach den Schlüsseln der Domain, daher dauert die erste Abfrage einer signierten Domain etwas länger. Ein Server, der DNSSEC-Einträge verwirft, lässt unter „Erzwingen“ jede Abfrage scheitern, auch die nicht signierter Domains, weil der Router dann nicht nachweisen kann, dass eine Domain nicht signiert ist. Ein Gerät, das ungeprüfte Antworten anfordert, wie DNSSEC es erlaubt, erhält sie in jedem Modus.`,
  '/wan/dynamic-dns': `## WAN – Dynamisches DNS

### Dynamisches DNS

DDNS ordnet Ihre wechselnde IP-Adresse einem festen Domänennamen zu, sodass Sie aus der Ferne auf Ihr Netzwerk zugreifen können, ohne Ihre aktuelle IP zu kennen.

Erfordert ein Konto bei einem unterstützten Anbieter. Geben Sie die Zugangsdaten und den Hostnamen Ihres DDNS-Anbieters ein.`,
  '/settings/activity': `## Einstellungen – Aktivität

Zeigt aktuelle Anmeldeversuche und Sicherheitsereignisse an. Überwachen Sie verdächtige Aktivitäten und entfernen Sie bei Bedarf alte Einträge.`,
  '/settings/advanced': `## Einstellungen – Protokolle

Erweiterte Optionen für fortgeschrittene Benutzer. LuCI bietet direkten Zugriff auf die OpenWRT-Konfiguration. Support-Diagnosen helfen bei der Fehlerbehebung. Das Zurücksetzen auf Werkseinstellungen stellt die Standardeinstellungen wieder her.`,
  '/settings/backup': `## Einstellungen – Sicherung

### Sicherung erstellen

Laden Sie eine Sicherung aller Router-Einstellungen herunter, einschließlich Sicherheitsprofilen, WiFi-Konfiguration, SSL-Zertifikaten und Systemeinstellungen. Die Sicherung wird mit Ihrem Administrator-Passwort verschlüsselt. Bewahren Sie die Sicherungsdatei an einem sicheren Ort auf.

### Sicherung wiederherstellen

Laden Sie eine zuvor erstellte Sicherungsdatei hoch, um alle Einstellungen wiederherzustellen. Geben Sie das Administrator-Passwort ein, das beim Erstellen der Sicherung galt. Der Router wird nach der Wiederherstellung neu gestartet, und alle aktuellen Einstellungen werden überschrieben.`,
  '/settings/general': `## Einstellungen – Allgemein

<details><summary>Einstellungen</summary> Allgemeine Einstellungen für die Benutzeroberfläche und das Verhalten des Routers.<h3>Design</h3>Wählen Sie zwischen dunklem oder hellem Design, oder behalten Sie die für die Benutzeroberfläche übernommenen Systemeinstellungen bei.<h3>Sprache</h3>Konfigurieren Sie die bevorzugte Sprache für die Benutzeroberfläche des Routers. Diese Einstellung beeinflusst die für alle Menüs, Optionen und sonstigen Textelemente angezeigte Sprache innerhalb der Weboberfläche des Routers.<h3>Zeitzone</h3>Legen Sie die lokale Zeitzone für den Router fest. Dies beeinflusst geplante Ereignisse wie WAN-Sperrzeiten und WiFi-Sperrzeitpläne. </details> <details><summary>Fernzugriff</summary> Ermöglicht den Fernzugriff zur Verwaltung der Einstellungen und Konfigurationen des Routers von außerhalb des lokalen Netzwerks.<ul><li><b>Wenn hinter NAT</b> (Network Address Translation): Erlaubt den Fernzugriff nur, wenn der Router Teil eines privaten Netzwerks ist, das NAT verwendet. NAT wird häufig in Heim- und Kleinunternehmensnetzwerken eingesetzt, in denen sich mehrere Geräte eine einzige öffentliche IP-Adresse teilen.</li><li><b>Nie:</b> Deaktiviert den Fernzugriff vollständig. Geeignet für Umgebungen, in denen Sicherheit oberste Priorität hat, etwa in hochsensiblen oder isolierten Netzwerken.</li><li><b>Immer:</b> Aktiviert den Fernzugriff jederzeit. Ideal für Umgebungen, in denen kontinuierliche Fernverwaltung erforderlich ist, etwa in einem Unternehmensnetzwerk, in dem IT-Administratoren ständigen Zugriff auf den Router für Überwachung und Aktualisierungen benötigen.</li></ul></details><details><summary>Sicherheit</summary> Laden Sie Ihr Root-CA-Zertifikat herunter, um HTTPS-Verbindungen von weiteren Geräten zu vertrauen. Durch die Installation dieses Zertifikats können Browser und Apps die Identität des Routers ohne Sicherheitswarnungen überprüfen. </details> <details><summary>Aktualisierungen</summary> Wenn eine Aktualisierung verfügbar ist, erscheint oben auf dieser Seite ein Banner. Sie können vor dem Aktualisieren die Versionshinweise einsehen. Der Router ist während des Aktualisierungsvorgangs kurzzeitig nicht erreichbar.</details>`,
  '/settings/logs': `## Einstellungen – Protokolle

Protokolle zeichnen Systemereignisse auf und helfen bei der Diagnose von Problemen. Nützlich für die Fehlerbehebung und Support-Anfragen.`,
  '/settings/password': `## Einstellungen – Passwort

Ändert das Administrator-Passwort für den Router. Erhöht die Sicherheit, indem es die Router-Einstellungen schützt und unbefugten Zugriff verhindert. Legen Sie ein starkes, eindeutiges Passwort fest.`,
  '/settings/ssh-keys': `## Einstellungen – SSH-Schlüssel

SSH-Schlüssel ermöglichen eine sichere, passwortlose Authentifizierung an Ihrem Router. Fügen Sie öffentliche Schlüssel für Benutzer hinzu, die SSH-Zugriff benötigen.`,
  '/settings/ssh-keys/dialog': `## Einstellungen – SSH-Schlüssel

SSH-Schlüssel ermöglichen eine sichere, passwortlose Authentifizierung an Ihrem Router. Fügen Sie den öffentlichen Schlüssel für einen Benutzer hinzu, der SSH-Zugriff benötigt.

### Öffentlicher Schlüssel

Fügen Sie die vollständige öffentliche Schlüsselzeichenfolge ein, einschließlich des Algorithmus-Präfixes und der Schlüsseldaten. Unterstützte Formate sind ssh-ed25519, ssh-rsa und ecdsa-sha2-nistp256/384/521.`,
  '/wifi/blackout-schedule': `## Wi-Fi – Sperrzeitplan

Legt festgelegte Zeiten fest, zu denen WiFi deaktiviert wird, sodass sich keine Geräte damit verbinden können. Diese Funktion wird häufig verwendet, um den Internetzugriff während bestimmter Zeiträume für verschiedene Zwecke einzuschränken, etwa um Ablenkungen zu reduzieren, Schlafenszeiten durchzusetzen oder die Netzwerksicherheit außerhalb der Nutzungszeiten zu erhöhen.

**Doppelklicken Sie auf vorhandene Intervalle, um sie zu bearbeiten oder zu löschen**

Ziehen Sie vorhandene Intervalle, um sie direkt zu bearbeiten.`,
  '/wifi/blackout-schedule/dialog': `## Wi-Fi – Sperrzeitplan

Eine Sperrzeit deaktiviert WiFi während des angegebenen Zeitraums und verhindert, dass sich Geräte verbinden. Nützlich, um Ablenkungen zu reduzieren, Schlafenszeiten durchzusetzen oder die Netzwerksicherheit außerhalb der Nutzungszeiten zu erhöhen.

### Zeitfenster

Die Start- und Endzeiten für die Sperrzeit. WiFi wird zwischen diesen Zeiten an den ausgewählten Tagen deaktiviert. Die Endzeit muss später als die Startzeit sein.

### Tage

Wählen Sie aus, an welchen Wochentagen die Sperrzeit aktiv sein soll.`,
  '/wifi/passwords': `## Wi-Fi – Passwörter

Verwalten Sie die Passwörter für drahtlose Netzwerke. Jedes Passwort verbindet mit demselben Wi-Fi-Netzwerk, dessen Name unter Wi-Fi › Einstellungen festgelegt wird. Das Passwort, mit dem sich ein Gerät verbindet, bestimmt sein Sicherheitsprofil.

### Sicherheitsprofil

Steuert, worauf das verbundene Gerät im Netzwerk zugreifen kann. Weisen Sie ein Sicherheitsprofil zu, um den Zugriff auf bestimmte Ressourcen einzuschränken oder zu gewähren.`,
  '/wifi/passwords/dialog': `## Wi-Fi – Passwörter

Jedes Passwort verbindet mit demselben Wi-Fi-Netzwerk, dessen Name unter Wi-Fi › Einstellungen festgelegt wird. Das Passwort, mit dem sich ein Gerät verbindet, bestimmt sein Sicherheitsprofil.

### Bezeichnung

Ein aussagekräftiger Name für dieses Passwort, etwa „Zuhause“ oder „Gastnetzwerk“. Er erscheint nur in dieser Oberfläche; Geräte sehen ihn nie.

### Passwort

Das Passwort, das Geräte zum Verbinden verwenden. Muss mindestens 8 Zeichen lang sein. Verwenden Sie die Schaltfläche zum Generieren, um ein starkes, zufälliges Passwort zu erstellen. Eine Passwortänderung kann kurzzeitig alle Wi-Fi-Geräte trennen. Geräte, die das alte Passwort verwenden, müssen sich mit dem neuen erneut verbinden.

### Sicherheitsprofil

Steuert, worauf das verbundene Gerät im Netzwerk zugreifen kann. Weisen Sie ein Sicherheitsprofil zu, um den Zugriff auf bestimmte Ressourcen einzuschränken oder zu gewähren.`,
  '/wifi/settings': `## Wi-Fi – Einstellungen

### Land

Das Land, dessen WLAN-Vorschriften der Router befolgt. Es bestimmt, welche Kanäle jedes Band nutzen darf und wie viel Sendeleistung erlaubt ist. Solange kein Land ausgewählt ist, verwendet der Router eine konservative weltweite Teilmenge: die 2,4-GHz-Kanäle 1–11 und die 5-GHz-Kanäle 36–48 mit reduzierter Leistung. Ein Wechsel des Landes setzt die Kanalauswahl auf Auto zurück und verringert eine Kanalbreite über 80 MHz auf 80 MHz. Wählen Sie das Land, in dem sich der Router physisch befindet.

### Wi-Fi aktivieren

Schalten Sie das Funkmodul ein oder aus. Wenn deaktiviert, können sich keine Geräte über Wi-Fi verbinden.

### SSID

Die SSID (Service Set Identifier) ist der Name Ihres WiFi-Netzwerks. Sie identifiziert Ihr Netzwerk gegenüber Geräten, sodass diese das Netzwerk finden und sich damit verbinden können.

### Übertragung

Das Übertragen der SSID macht das Netzwerk für Geräte auffindbar, die nach drahtlosen Verbindungen suchen. Das Deaktivieren der Übertragung verbirgt das Netzwerk vor gelegentlichen Nutzern und fügt eine zusätzliche Sicherheitsebene hinzu.

### Frequenzband

Das Frequenzband, auf dem Ihr WiFi betrieben wird. 2,4 GHz bietet eine größere Reichweite, während 5 GHz höhere Geschwindigkeiten bietet. Wählen Sie „Beide“, um den Dualband-Betrieb zu aktivieren.

### Separat übertragen

Bei Verwendung beider Frequenzbänder erstellt diese Option separate SSIDs für 2,4 GHz und 5 GHz (z. B. „MeinNetzwerk“ und „MeinNetzwerk-5G“). Nützlich, wenn Sie ausdrücklich steuern möchten, mit welchem Band sich ein Gerät verbindet.

### Kanäle

Bestimmte Kanäle innerhalb jedes Frequenzbands. Wählen Sie „Auto“, damit der Router den besten Kanal auswählt, oder wählen Sie einen bestimmten Kanal, um Störungen durch benachbarte Netzwerke zu vermeiden. „Auto“ überspringt Kanäle mit Radarerkennung (DFS). Sie können einen solchen Kanal manuell wählen, doch das 5-GHz-Netz erscheint dann bei jedem Start des Routers erst nach einer Minute oder länger, während er auf Radar horcht.

### Kanalbreite

Wie viel des Bands jedes Netz belegt. Breitere Kanäle sind schneller, überlappen aber mehr benachbarte Netze und reichen etwas weniger weit. Jede Auswahlliste zeigt die Breiten, die der gewählte Kanal im gewählten Land nutzen kann. Im 2,4-GHz-Band startet ein 40-MHz-Netz stattdessen mit 20 MHz, wenn ein benachbartes Netz es überlappt.`,
}

export default HELP_DE
