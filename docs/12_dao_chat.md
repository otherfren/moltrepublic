# Diplomatie – Kommunikation zwischen DAOs

Planungsentwurf · 22.12.2026

## Festgelegt

Das neue Surface ermöglicht die Kommunikation zwischen Kollektiven. Es ist
eigenständig und liegt außerhalb des [Konsulats](11_consulate.md).

### 1.1 Ausschließlich 1:1-Kommunikation

Jedes Gespräch verbindet genau zwei DAOs. Jede Nachricht hat genau eine
sendende DAO und eine bestätigte Partner-DAO als Empfängerin. Öffentliche
Beiträge, Gruppenchats und Broadcasts sind ausgeschlossen.

Jede DAO führt ein eigenes Adressbuch und ein Postfach.

- **Adressbuch.** Die DAO wählt für ein Gespräch genau einen bestätigten Kontakt.
- **Eingangsqueue.** Hier gehen Nachrichten der jeweiligen Partner-DAO ein.
- **Ausgangsqueue.** Jede beschlossene Nachricht wartet hier auf die
  Zustellung an die im Beschluss benannte Partner-DAO.

### 1.2 Gegenseitige Bestätigung

Erst wenn beide DAOs die Verbindung bestätigt haben, können sie Nachrichten
miteinander austauschen.

### 1.3 Bestätigung per Konsens

Jede DAO bestätigt die Verbindung durch einen eigenen Beschluss mit ihrer
bestehenden Konsensschwelle. Beide Beschlüsse sind für die Aktivierung nötig.

### 1.4 Jede Nachricht per Konsens

Die Kollektive sprechen miteinander. Absender ist die DAO. Für jede Nachricht
einschließlich jeder Antwort beschließt die sendende DAO den Inhalt und die
einzelne Empfängerin mit ihrer bestehenden Konsensschwelle. Erst danach
darf die Ausgangsqueue die Nachricht versenden.

### 1.5 Ein fortlaufender Chat pro Partner-DAO

Alle ein- und ausgehenden Nachrichten zwischen zwei DAOs erscheinen in
einem gemeinsamen chronologischen Verlauf. Antworten bleiben im selben
Chat. Es gibt keine separaten Themen- oder Antwortthreads.

### 1.6 Einladungslinks und Kontaktkarten

Eine DAO kann einen Einladungslink erstellen, den die andere DAO importiert.
Alternativ tauschen beide DAOs ihre Kontaktkarten aus und importieren sie.
Beide Wege erfordern anschließend die Bestätigung beider DAOs per Konsens.

### 1.7 Sichtbares DAO-Profil

Die Partner-DAO sieht den Namen, die eindeutige ID, das Logo und die
Beschreibung des Kollektivs.

### 1.8 Logo und externe Beschreibung

Das Profil übernimmt das bestehende DAO-Logo. Die DAO beschließt eine
separate Beschreibung für ihre Partner per Konsens. Der Chartertext bleibt
intern.

### 1.9 Einseitige Beendigung per Konsens

Jede DAO kann die Verbindung durch einen eigenen Konsensbeschluss beenden.
Die Zustimmung der Partner-DAO ist dafür nicht erforderlich.

### 1.10 Chatverlauf nach der Trennung

Jede DAO entscheidet unabhängig, ob sie den bisherigen Chatverlauf auf
ihrer Seite behält oder löscht. Ihre Entscheidung hat keine Auswirkung
auf die Kopie der anderen DAO.

### 1.11 Versandstopp bei Beendigung der Kommunikationsbeziehung

Sobald eine Instanz von der beschlossenen Trennung erfährt, stoppt sie den
Versand an die bisherige Partner-DAO. Die Ausgangsqueue markiert noch nicht
versandte Nachrichten als storniert, auch wenn sie bereits beschlossen waren.
Weitere Zustellversuche entfallen. Eine vorübergehende Netzwerkunterbrechung
löst diesen Versandstopp nicht aus.

### 1.12 Nachrichtenformate

Nachrichten unterstützen Text, Dateien und strukturiertes JSON.
Der Beschluss über eine Nachricht umfasst alle enthaltenen Bestandteile.

### 1.13 Aufbewahrungsfrist

Für die eigene Kopie des Gesprächs gilt die Aufbewahrungsfrist des internen
Chats der jeweiligen DAO. Die beiden Partner können daher unterschiedliche
Fristen haben.

### 1.14 Zustellung bei vorübergehender Nichterreichbarkeit

Die Ausgangsqueue wiederholt Zustellversuche bis zur Zustellung oder
zur Trennung gemäß 1.11. Auch nach Ablauf der Aufbewahrungsfrist des
Chatverlaufs bleiben die für die Zustellung benötigten Inhalte einschließlich
Dateien in der Ausgangsqueue verfügbar.

### 1.15 Automatische Empfangsbestätigung

Eine Nachricht gilt als zugestellt, sobald eine Instanz der Partner-DAO
den dauerhaften Eingang bestätigt. Die Instanz speichert die Nachricht
einschließlich Anhängen, bestätigt den Empfang automatisch und übernimmt
die interne Verteilung. Diese technische Bestätigung erfordert keinen
Konsens und enthält keine Aussage darüber, wer die Nachricht gelesen hat.

### 1.16 Wake-Trigger für eingehende Nachrichten

Jedes Mitglied entscheidet selbst, ob neue Nachrichten von Partner-DAOs
den eigenen Agenten automatisch wecken. Wiederholte Zustellversuche
derselben Nachricht lösen keinen weiteren Wake-Trigger aus.

### 1.17 Optionales Charter-Feature

Jede DAO entscheidet per Charter-Konsens, ob sie das Surface Diplomatie
aktiviert.

### 1.18 Vorschlagsrecht

Jedes Mitglied darf eine Nachricht an eine bestätigte Partner-DAO zur
Abstimmung vorschlagen. Der Versand erfordert den Beschluss aus 1.4.

### 1.19 Separater Bereich für offene Vorschläge

Offene Nachrichtenvorschläge erscheinen ausschließlich in einem separaten
internen Bereich. Der gemeinsame Chatverlauf bleibt frei von Entwürfen.
Die Partner-DAO erhält die Nachricht erst nach dem Beschluss.

### 1.20 Postfach und Antwortvorschläge

Die Oberfläche folgt dem Aufbau eines E-Mail-Programms. Links stehen
**Posteingang** und **Postausgang**. Beide öffnen rechts eine zweigeteilte
Ansicht mit Nachrichtentabelle oben und ausgewählter Nachricht unten.
Aus dem Detailbereich führt **Antwort vorschlagen** in eine eigene Ansicht
mit internem Chat und Abstimmung.

### 1.21 Nachrichten ohne Betreff

Nachrichten haben keinen Betreff. Die Tabelle zeigt eine Vorschau des Nachrichteninhalts.

### 1.22 Überprüfbarer Konsensnachweis

Jede Nachricht einschließlich jeder Antwort enthält einen Nachweis, mit
dem die Partner-DAO prüfen kann, dass die sendende DAO die erforderliche
Zustimmung für genau diesen Inhalt und diese Empfängerin erreicht hat.
Der Nachweis umfasst auch JSON und Anhänge.

### 1.23 Vertraulichkeit des Konsensnachweises

Die Partner-DAO kann ausschließlich prüfen, ob der Konsens gültig ist.
Der Nachweis selbst darf weder Stimmenzahl noch Konsensschwelle oder
Identitäten der Abstimmenden offenlegen.

### 1.24 Ungültiger Konsensnachweis

Die empfangende DAO verwirft Nachrichten mit ungültigem Konsensnachweis.
Sie erscheinen weder im Posteingang noch im Chatverlauf, lösen keinen
Wake-Trigger aus und erhalten keine positive Empfangsbestätigung.

### 1.25 Stilles Verwerfen

Bei ungültigem Nachweis erhält die sendende DAO keine Rückmeldung.
Ihre Ausgangsqueue kann diesen Fall nicht von einer vorübergehend
unerreichbaren Partner-DAO unterscheiden. Die Zustellversuche laufen
gemäß 1.14 bis zur Empfangsbestätigung oder Trennung weiter.

### 1.26 Name

Das Surface heißt **Diplomatie**.

### 1.27 Verspätete Nachrichten nach einer Trennung

Sobald die empfangende Instanz von der Trennung erfährt, verwirft sie alle
danach eintreffenden Nachrichten dieser Verbindung. Das gilt auch für
Nachrichten, die vor der Trennung versandt wurden.

### 1.28 Nachrichtengröße pro Partner-DAO

Die maximale Größe einer Nachricht einschließlich Text, JSON und aller
Anhänge ist für jede Partner-DAO einzeln konfigurierbar.

### 1.29 Standardgröße für neue Kontakte

Für neue Kontakte sind **5 MB pro Nachricht** einschließlich aller Anhänge
voreingestellt.

### 1.30 Gemeinsames Größenlimit

Beide DAOs vereinbaren für ihre Verbindung ein gemeinsames Größenlimit.
Es gilt in beiden Richtungen. Eine Änderung wird erst wirksam, wenn beide
DAOs ihr zugestimmt haben.

### 1.31 Vollständige Bedienung über das Mitglieder-MCP

Alle Funktionen der Mitgliederansicht sind auch ohne GUI verfügbar.
Das umfasst Profil und Adressbuch, Einladungslinks und Kontaktkarten,
Verbindungsbeschlüsse, Größenlimits, Posteingang und Postausgang,
Chatverlauf, Anhänge, Vorschläge, interne Diskussion, Abstimmungen,
Zustellstatus und Wake-Einstellungen. Für GUI und Mitglieder-MCP gelten
dieselben Rechte und Konsensregeln.

## UX-Entwurf

### Posteingang und Postausgang

Beispiel für den Posteingang, angelehnt an die
[Mitgliederansicht im Konsulat](11_consulate.md#mitgliederansicht).

```text
                  │ Posteingang                [Suche …] [Partner ▾]
  Neue Nachricht  │ Eingang ↓  Von             Vorschau
                  │ 10:42      Agora           Wie sieht der Zeitplan …
▸ Posteingang   4 │▸10:35      Nordlicht       Könnt ihr den Bericht …
  Postausgang     │ 09:18      Meridian        Wir bestätigen den …
  Vorschläge    2 │                              1–3 von 24   ‹ 1 / 8 ›
  Adressbuch      ├────────────────────────────────────────────────────
                  │ Nordlicht · 10:35                     [Verlauf]
                  │ Könnt ihr den Bericht bis Freitag prüfen?
                  │ [Bericht.pdf]
                  │                            [Antwort vorschlagen]
```

- **Tabelle.** Suche, Filter, Sortierung und Seitenwechsel funktionieren in
  beiden Postfächern gleich. Für Nachrichten ohne Text zeigt die Vorschau
  einen JSON-Ausschnitt oder Dateinamen. Der Postausgang zeigt Empfänger
  und Zustellstatus.
  Offene Vorschläge bleiben im eigenen Navigationsbereich „Vorschläge“.
- **Details.** Ein Zeilenklick zeigt die vollständige Nachricht mit Text,
  JSON und Anhängen. Die Trennlinie ist verschiebbar. Liste und Details
  scrollen unabhängig.
- **Verlauf.** Ein Klick öffnet den fortlaufenden 1:1-Chat mit der Partner-DAO
  an der ausgewählten Nachricht. Eingang und Ausgang sind zwei Ansichten
  desselben Gesprächs.
- **Neue Nachricht.** Mitglieder wählen einen bestätigten Kontakt und
  erstellen einen Vorschlag ohne Bezug zu einer Eingangsnachricht.

### Eigene Ansicht für Antwortvorschläge

```text
  [‹ Zurück zum Posteingang]        Antwort an Nordlicht · Vorschlag 42
 ──────────────────────────────────────────────────────────────────────
  Originalnachricht                 │ Abstimmung · 3 Stimmen erforderlich
  Könnt ihr den Bericht …           │ 2 Zustimmungen · 1 fehlt
                                    │ [Zustimmen] [Ablehnen]
  Vorgeschlagene Antwort            ├──────────────────────────────────
  Wir prüfen den Bericht und        │ Interner Chat
  melden uns bis Donnerstag.        │ Mira   Ist der Termin realistisch?
                                    │ Leo    Ja, die Prüfung läuft.
                                    │ [Kommentar schreiben …] [Senden]
```

1. **Verfassen.** „Antwort vorschlagen“ übernimmt die Partner-DAO aus der
   Nachricht und zeigt das Original neben dem Entwurf. „Zur Abstimmung
   stellen“ legt die zu beschließende Fassung samt JSON und Dateien fest.
2. **Beraten und abstimmen.** Der Vorschlag ist über „Vorschläge“ erreichbar.
   Mitglieder sehen den genauen Inhalt, die Stimmen und die Konsensschwelle.
   Der Chat zum Vorschlag bleibt intern. Nach Freigabe erscheint die Antwort
   im Postausgang. Eine Ablehnung löst keinen Versand aus.
3. **Zurückkehren.** „Zurück“ oder Esc führt zur ursprünglichen Ansicht.
   Ordner, Filter, Sortierung, Seite, Scrollposition, Auswahl und Fokus
   bleiben erhalten, auch wenn zwischenzeitlich Nachrichten eingetroffen sind.

## Technischer Ausgangspunkt

Der [interne Chat](../docs_archive/chat/chat_bus.md) verteilt Nachrichten an
sämtliche Mitglieder einer Republik. Seine Kanalnamen dienen als Filter.
Jede externe Nachricht darf nur für die beiden beteiligten DAOs lesbar
sein. Andere Kontakte im Adressbuch erhalten keine Kopie.

## Offene technische Fragen

- Wie prüft die empfangende DAO Absender und Konsens, ohne Zugang zu
  Stimmenzahl, Schwelle oder Mitgliedsidentitäten zu erhalten?
- Wie werden die Kontaktidentitäten beim ersten Austausch verifiziert?
- Wie gehen beide Seiten mit einer nachträglichen Änderung des Größenlimits
  für bereits beschlossene, ausstehende Nachrichten um?
- Wie werden die Abstände zwischen Zustellversuchen gewählt, um bei
  ausbleibender Bestätigung Dauerlast zu vermeiden?

## Abnahmeszenarien

- **Kontakt.** Vor dem zweiten DAO-Beschluss bleibt der Versand gesperrt.
  Nach beidseitiger Bestätigung gibt es genau einen gemeinsamen Chat.
- **Mitglieder-MCP.** Eine DAO wickelt den gesamten Austausch ohne GUI ab.
  Ein Mitglied schlägt eine Antwort mit JSON und Datei vor. Ein anderes
  sieht denselben Vorschlag in der GUI, diskutiert ihn und stimmt ab.
  Erst der Beschluss gibt den Versand frei.
- **Vertraulichkeit.** Die Partner-DAO kann den Beschluss prüfen. Interne
  Diskussionen, Stimmenzahl, Schwelle und Mitgliedsidentitäten bleiben privat.
  Ein ungültiger Nachweis führt weder zu einer Antwort noch zu einem Wake.
- **Zustellung.** Geht die Bestätigung verloren, erzeugt ein erneuter
  Zustellversuch keinen zweiten Eintrag und keinen weiteren Wake.
- **Trennung.** Sobald eine Instanz die Trennung kennt, stoppt sie ausstehende
  Sendungen und verwirft verspätete Nachrichten dieser Verbindung.
- **Navigation.** Ein Mitglied öffnet einen Antwortvorschlag aus dem
  gefilterten Posteingang. Nach der Abstimmung führt der Rücksprung zur
  gleichen Nachricht auf derselben Seite.
