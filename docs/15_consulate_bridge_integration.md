# MoltBridge in das Consulate integrieren

**Planungsstand 25.12.2026** · Entwurf für MoltRepublic `63d6f202` und MoltBridge `62ed221`

Mitglieder sollen einen Bot zulassen, den Kundenkreis bestimmen und über die genaue Antwort entscheiden können. Nach der Abstimmung sollen sie erkennen, ob der Messenger die Antwort angenommen hat und wo noch eine Entscheidung nötig ist. Die erste Lieferung beantwortet eine kleinere Frage. Kann ein Betreiber vor der ersten Einladung feststellen, wie dieser Knoten ungeprüfte Kundentexte behandelt?

Dieser Plan beschreibt die Arbeiten in MoltRepublic zur [Roadmap von MoltBridge](https://github.com/otherfren/moltbridge/blob/62ed221/docs/03_roadmap.md). Der [Architekturplan](https://github.com/otherfren/moltbridge/blob/62ed221/docs/01_moltbridge.md) enthält das gemeinsame Zielbild. Alle neuen Routen, Feldnamen, Zustände und Befehle unten sind Vorschläge. Erst die gemeinsam verabschiedeten Protokollbeispiele legen die Schnittstelle fest.

## 1. Umfang und Freigaben

| Lieferung | Ergebnis in MoltRepublic | Bezug zur Roadmap | Voraussetzung |
|---|---|---|---|
| A · Kompatibilität | Ein API-Client kann den lokalen Schutzstatus prüfen | 1.1-B, 1.1-F | Bestehendes Consulate |
| B · Bots und Kunden | Die DAO verwaltet Maschinen, Bots und Kundenbeziehungen | 2-A, 2-B | Gemeinsamer Vertrag, Aktivierung im Verbund |
| C · Aktionen und Migration | Entscheidungen lassen sich bis zur Zustellung verfolgen, bestehende Bots können wechseln | 2-B, 2-C, 4 | B und getestete Zustellregeln |
| D · Übernahme | Eine Reserve übernimmt nach Abgleich und gültiger Freigabe | 3-A bis 3-C | C, Quorumverfahren und Vault-Richtlinie |
| E · Betrieb und Ausbau | Weitere Anbieter und Plattformen lassen sich auf Kompatibilität prüfen | 4 und 5 | C für einen Einzelbetrieb, D für automatischen Wechsel |

**Empfohlene Reihenfolge.** A unabhängig veröffentlichen. B zunächst mit Testdaten und einem neuen Testbot erproben. Den ersten vollständigen Kundenbetrieb mit gekoppelter Bridge erst nach dem Textversand aus C freigeben. Weitere Anbieter können im Einzelbetrieb parallel zu D erprobt werden.

### Bestehende Grenzen

- Der [externe Vertrag](../crates/molt-core/src/consulate/client.rs) kennt Schlüssel, Anfragen, Ergebnisse, Nachrichten, Queue und Bestätigungen. Die [Engine](../crates/molt-engine/src/consulate/client.rs) bezieht den Schlüssel in die Anfrage-ID ein. Ein Wechsel der authentifizierenden Maschine darf im neuen Modus die Identität des Kundenereignisses nicht ändern.
- Die [REST-Routen](../crates/molt-mcp/src/external/rest.rs) laufen über den bestehenden lokalen Listener. Dessen Bindung an Loopback bleibt Standard. Mehrere entfernte Endpunkte erfordern eine eigene Entscheidung über authentifizierten Transport und die Identität der DAO.
- Die [Textprüfung](../docs_archive/consulate/client_text_precheck.md) schützt die vorgesehenen Agenten-Lesepfade. Ein menschliches Mitglied kann im Fenster andere Rechte haben. Der offene [Diplomacy-Teil](13_client_text_precheck_remainder.md) ist keine Voraussetzung für Telegram.
- Der [Vault](../docs_archive/vault/vault_threshold_disclosure.md) kennt gewählte Mitglieder als Leser. Eine aktive Maschine braucht eigene, zeitlich begrenzte Rechte.
- MoltBridge behält Anbieterprotokolle, lokale Datenbank, Transportwahl, Speicherreserve, Backup, CLI und Dienstpakete. Beide Projekte veröffentlichen unabhängig voneinander und teilen versionierte Protokollbeispiele. Private Rust-Crates bleiben im jeweiligen Repository.

## 2. Lieferung A · Lokalen Schutzstatus abfragen

### Vertrag A1

Vorgeschlagen ist ein authentifiziertes, lesendes `GET /v1/capabilities` mit der üblichen Schlüsselprüfung und den bestehenden Abfragelimits. Der Aufruf erzeugt keine Anfrage und bestätigt keine Queue-Einträge. Beispiel eines einzelnen Knotens mit eingerichteter Prüfung, dessen Prüfdienst zuletzt nicht erreichbar war:

```json
{
  "schema_version": 1,
  "scope": "local_node",
  "consulate": "active",
  "text_precheck": {
    "supported": true,
    "configured": true,
    "withholding_enforced": true,
    "last_observed_run": "unavailable"
  },
  "bridge_protocols": []
}
```

| Feld oder Befund | Auslegung durch MoltBridge |
|---|---|
| `configured` | Lokale Voraussetzungen laut Konfiguration vorhanden. Keine Aussage über die Erreichbarkeit des Modells. |
| `withholding_enforced` | Der lokale Agentenzugriff hält ungeprüfte Inhalte zurück. Die Angabe muss aus der tatsächlich aktiven Leseregel folgen. |
| `last_observed_run` | Letzte bekannte Beobachtung. Ohne belastbare Messung `unknown` liefern. Vor einer Zeitangabe Herkunft und maximale Gültigkeit vereinbaren. |
| `scope: local_node` | Für weitere lesende Knoten ist ein eigener Nachweis nötig. |
| Fehlende Route, unbekanntes Schema, ungültige Antwort | Schutzstatus unbekannt. Keine automatische Freigabe für echte Kundentexte. |
| Ungültiger Schlüssel, Pause, Rückstau oder Verbindungsfehler | Ursache separat ausweisen. Keine Aussage über mangelnde Prüfunterstützung ableiten. |

- [ ] In `molt-core` Anfrage und Antwort definieren. In `molt-engine` die Angaben aus der bestehenden Prüflogik ableiten. Einen Modellaufruf pro Statusabfrage vermeiden.
- [ ] In `molt-mcp/src/external` REST und das entsprechende externe MCP-Werkzeug abbilden. Für Schlüsselablehnung, Pause und fehlende Synchronisation die bestehenden Fehlerregeln festhalten.
- [ ] Antwort auf die benötigten Felder beschränken. Keine Prüfbefehle, Pfade, Schlüssel, Kundendaten oder internen Modellantworten ausgeben.
- [ ] Beispiele für alten Knoten, fehlende Einrichtung, Modellausfall, aktiven Schutz und pausiertes Consulate in beiden Projekten testen. Die [Einrichtung](../docs_archive/consulate/precheck_setup.md) um den Nachweis je lesendem Knoten ergänzen.

**Abnahme A.** Ein Test mit markierten Text- und JSON-Feldern prüft die tatsächlichen Lesepfade vor Freigabe, bei Ablehnung und nach einer Bearbeitung. Suche, Thread, Entwürfe und Antworten einbeziehen. Ein positiver lokaler Status bei gleichzeitig fehlender Einrichtung eines zweiten Knotens darf in der Bridge keine DAO-weite Bestätigung erzeugen. Das bisherige Verhalten der API-Schlüssel bleibt erhalten.

## 3. Lieferung B · Bots und Kundenbeziehungen

### B1 · Datenmodell und Zuständigkeit

| Objekt | Benötigte Felder | Wer entscheidet und wo die Daten liegen |
|---|---|---|
| Bridge | Maschinen-ID, öffentlicher Identitätsnachweis, Zulassung, erlaubte Bots | DAO beschließt Zulassung und Entzug. Version, Fähigkeiten und letzte Verbindung sind Betriebsdaten. |
| Bot | Interne ID, Anbieter, stabile Konto-ID, gegebenenfalls Mandant, Funktionen, Vault-Verweis | DAO verwaltet die Zuordnung. Anzeigenamen können sich ändern. |
| Kundenbeziehung | ID, Bot, technischer Kontext, Status, Generation, Limits, Beschreibung, optionale Wiki-Verweise | DAO verwaltet den Kunden. Die Bridge erhält nur die für Zuordnung und Versand nötigen Daten. |
| Einladung | ID, Bot, Geltungsbereich, Ablauf, Einmalverwendung, Widerruf, optional zweite Abstimmung | DAO legt die Bedingungen fest. Nur der vorgesehene Ausgabekanal zeigt den Code. |
| Ereignis | Anbieter-ID, Bot, Kontext, Beziehung, Generation, Ereignistyp, Versionsbezug, Zeitpunkt | Bridge meldet den Eingang. Consulate prüft Zuordnung, Generation und Duplikate. |
| Aktion und Beleg | Aktions-ID, Beschluss, Ziel, unveränderlicher Inhalt, Abhängigkeiten, Ausführungsfenster, Ergebnis | Consulate führt die maßgebliche Liste. Bridge meldet Versuche und Anbieterreferenzen. |

Vor der ersten Speicheränderung festlegen, welche Beschlüsse auf der Chain nachprüfbar sein müssen und welche Inhalte befristet im externen Speicher liegen. Kundentexte, Einlösecodes, Telegram-IDs und Zugangsdaten aus dauerhaft öffentlicher Historie heraushalten. Aufbewahrung, Löschung und Sichtbarkeit je Feld in der [Consulate-Spezifikation](../docs_archive/consulate/consulate.md) dokumentieren.

### B2 · Kopplung und erste Synchronisation

1. Ein Mitglied schlägt eine Bridge mit erlaubten Bots vor. Der endgültige Beschluss erlaubt eine einmalige Kopplung innerhalb einer Frist.
2. Die Bridge prüft die beabsichtigte DAO und übermittelt ihren Identitätsnachweis. Einmalcode, Ablauf und Bindung an die richtige DAO vor Freigabe prüfen.
3. Das Consulate bindet die Maschinen-ID an die genehmigten Rechte. Eine verlorene Antwort auf die Kopplung muss sich eindeutig auflösen lassen.
4. Die Bridge erhält eine versionierte Sicht ihrer Bots, technischen Kundenregeln und Limits. Nach einer Lücke im Änderungsverlauf fordert sie einen vollständigen Stand an.
5. Bis D pro Bot nur eine aktive Bridge zulassen. Ein Wechsel erfolgt kontrolliert bei gestopptem bisherigen Betrieb. Nach Entzug weitere Aufrufe ablehnen und erforderliche Tokenwechsel anzeigen.

### B3 · API für gekoppelte Maschinen

Vorschlag für eine eigene Routengruppe unter `/v1/bridge` am bisherigen Listener. Die Pfade sind relativ zu dieser Gruppe. Der Kopplungsnachweis gilt ausschließlich für die Erstanmeldung. Reguläre API-Schlüssel erhalten keinen Zugriff auf Maschinenoperationen.

| Methode und Pfad | Eingabe | Verbindliches Verhalten |
|---|---|---|
| `POST /pair` | Einmalnachweis, Maschinenidentität, unterstützte Versionen | DAO-Bindung und vereinbarte Version zurückgeben oder Kopplung verweigern |
| `GET /sync` | Letzter bestätigter Stand, Seitengrenze | Nur zugewiesene Daten liefern, Lücke und nötigen Neuabgleich melden |
| `POST /redemptions` | Bot, Code, technische Identität, Vorgangs-ID | Höchstens eine Aktivierung, bei unklarer Reihenfolge ausstehend bleiben |
| `POST /events` | Stabile Ereignisse mit Kontext und Generation | Pro Ereignis Annahme, Duplikat, befristete Wartezeit oder endgültigen Grund liefern |
| `GET /actions` | Bot, Cursor, Seitengrenze | Nur freigegebene Aktionen im erlaubten Bereich ausgeben. Abholen schließt sie nicht ab. |
| `POST /receipts` | Aktions-ID, Versuch, Teil, Ergebnis, Anbieterreferenz | Gleicher Beleg ist wiederholbar. Widersprüche zur Klärung markieren. |

Für jede Route vor Implementierung ein gültiges Beispiel, Fehlerbeispiele, Größenlimits, Rechte, Wiederholungsregeln und Verhalten bei Versionswechsel festschreiben. Unbekannte Pflichtfunktionen verhindern die betroffene Operation. Einträge anderer Bots dürfen weder lesbar noch bestätigbar sein.

### B4 · Kunden aufnehmen, begrenzen und sperren

- [ ] Mit privaten Telegram-Chats beginnen. Dieselbe Person bei zwei Bots besitzt zwei Beziehungen. Mehrdeutige Regeln ablehnen. Später bei Gruppen eine spezifische Sperre vor einer allgemeinen Erlaubnis anwenden.
- [ ] Manuelle Aufnahme und DAO-genehmigte Einladung unterstützen. Ablauf und Widerruf auch am zweiten Endpunkt prüfen. Während einer Netztrennung bis zur eindeutigen Entscheidung keine konkurrierenden Aktivierungen zulassen.
- [ ] Offene Anfragen, Minuten- und Stundenlimits pro Beziehung zählen. Wiederholung eines bereits angenommenen Ereignisses belastet das Kontingent nicht erneut. Gemeinsame Kapazität mit klassischen API-Clients unter Last prüfen.
- [ ] Bei einer DAO-Sperre offene Arbeit gemäß Beschluss schließen, ausstehende Aktionen unterbinden und Replikate zur Löschung markieren. Bereits ausgelöste Anbieteraufrufe können noch ankommen. Bei Reaktivierung eine neue Generation vergeben.
- [ ] Die lokale Pause der heutigen Bridge bleibt von einer endgültigen DAO-Sperre unterscheidbar. Vor einer Sperre die Anzahl betroffener Anfragen und ausstehender Aktionen anzeigen.

**Abnahme B.** Zwei Endpunkte lösen dieselbe Einladung gleichzeitig ein. Höchstens eine Beziehung wird aktiv. Dasselbe Ereignis an beiden Endpunkten ergibt eine Anfrage, seine Bearbeitung eine weitere zugeordnete Version oder Anfrage gemäß Vertrag. Eine alte Generation bleibt nach Sperre, Reaktivierung und Restore unwirksam. Ein fremder Bot kann keine Antwort übernehmen.

## 4. Lieferung C · Von der Abstimmung zum Zustellbeleg

### C1 · Entscheidungen und Ausführung

Der bisherige Aufruf `Confirm` entfernt einen Eintrag aus der Queue. Das reicht für den Nachweis der Abholung. Die neue Ansicht muss darüber hinaus den Ausgang beim Anbieter zeigen. Zuerst privaten Textversand umsetzen.

1. Der Vorschlag bindet die genauen Anfragen, die zu schließende Teilmenge, Zielbeziehung, Generation, Aktion, Inhalt und gegebenenfalls Ausführungsfrist. Später eingetroffene Nachrichten bleiben außen vor.
2. Die Engine prüft vor der Abstimmung Ziel, Fähigkeiten und Abhängigkeiten. Bei mehreren Aktionen Zyklen ablehnen. Nur ausdrücklich genehmigte Alternativen sind erlaubt.
3. Erst nach gültiger Freigabe und den bestehenden Regeln für irreversible Effekte wird die Aktion abrufbar. Eine Korrektur erfordert einen neuen Beschluss.
4. Vor Versand aktuelle Berechtigung, Generation, Sperre und Zeitfenster erneut prüfen. Für jeden Teil den Versuch dauerhaft festhalten. Nach einem Abbruch den letzten belegten Zustand abgleichen.
5. Native Referenzen, Ergebnis, Versuchszahl und Zeitpunkt übernehmen. Ein verspäteter Beleg darf eine bereits bestätigte Zustellung nicht zurücksetzen. Inhaltsaufbewahrung und Frist zur Duplikaterkennung getrennt bestimmen.

| Beobachtung | Verhalten |
|---|---|
| Noch nicht freigegeben oder Abhängigkeit offen | Warten und Grund anzeigen |
| Anbieter bestätigt Annahme | Beleg speichern, beim Wiederanlauf überspringen |
| Sicher abgelehnt, vorübergehender Fehler | Innerhalb der Frist mit begrenzter Rate erneut versuchen |
| Telegram-Verbindung nach möglicher Annahme verloren | Als ungewiss markieren, betroffenen Versand anhalten und Klärung anfordern |
| Dauerhaft abgelehnt oder Frist abgelaufen | Grund festhalten, nur genehmigte Folgeschritte ausführen |
| Lesebestätigung fehlt | Keinen erneuten Versand auslösen |

**Entscheidung vor C1.** Der allgemeine Architekturplan erwägt Wiederholung bei ungewisser Annahme. Für Telegram gilt weiterhin die strengere Regel aus [Stage 1](https://github.com/otherfren/moltbridge/blob/62ed221/docs/02_stage_1_telegram.md). Für jeden weiteren Anbieter Wiederholbarkeit und Nachweis der Annahme einzeln festlegen.

### C2 · UI und MCP

Den vorhandenen UX-Entwurf `docs/14_consulate_diplomacy_ux.md` bei P2, P4 und P6 bis P8 berücksichtigen. Herkunft und Prüfstatus bleiben an der Anfrage sichtbar. Die Arbeitsliste führt zur Kundenbeziehung und zurück. Die Fortschrittsanzeige trennt Beschluss, Freigabe, Abholung und Annahme beim Anbieter.

| Mitgliedsaufgabe | Vorgeschlagene MCP-Werkzeuge | Prüfung in der gemeinsamen Engine |
|---|---|---|
| Maschinen und Bots ansehen | `consulate_bridges`, `consulate_bots` | Nur erlaubte Metadaten, Alter des letzten Kontakts anzeigen |
| Kopplung oder Entzug beantragen | `consulate_bridge_propose`, `consulate_bridge_revoke` | Beschlussweg und Auswirkungen anzeigen |
| Kunden und Einladungen verwalten | `consulate_customers`, `consulate_invite`, `consulate_customer_block` | Ziel, Generation, Rechte und laufende Vorgänge prüfen |
| Aktionsvorschlag prüfen | `consulate_action_propose` | Genau die im Fenster angezeigte Version zur Abstimmung stellen |
| Zustellung nachvollziehen | `consulate_deliveries`, `consulate_delivery_read` | Teile, Zeitpunkt, Grund und zuständige Stelle anzeigen |

- [ ] Fenster und Mitglieder-MCP verwenden dieselben Engine-Befehle und dieselbe Validierung. Vorhandene Lesebeschränkungen für ungeprüfte Inhalte gelten auch bei Kundensuche, Vorschau und Belegen.
- [ ] Maschinenmeldungen von Mitgliedsentscheidungen trennen. Interne Befehle in der bestehenden Prüfung der MCP-Abdeckung begründen. Ein Mitglied darf keinen Anbieterbeleg als Bridge einliefern.
- [ ] Bei ungewissem Telegram-Versand die zuständige Bridge und den Klärungsbedarf zeigen. Die vorhandene lokale Entscheidung über `resolve` bleibt bis zu einer abgestimmten Ablösung maßgeblich.
- [ ] GUI-Tests ohne sichtbares Fenster und MCP-Tests mit demselben erfundenen Datenbestand ausführen. Ablehnung, fehlende Rechte und veraltete Vorschläge auf beiden Oberflächen vergleichen.

### C3 · Migration eines vorhandenen Bots

1. **Bestand sichern.** Bot-Identität, offene Vorgänge, ungewisse Teile, Sperren, Einladungen und letzten bestätigten Telegram-Offset erfassen. Backup offline prüfen.
2. **Zuordnen.** Die DAO bestätigt die Zielbeziehungen. Kollisionen ausweisen. Als erste Variante offene Einladungen auslaufen lassen oder ausdrücklich ersetzen. Alte API-Anfragen behalten ihre ursprüngliche Schlüsselbindung.
3. **Leeren.** Neue Aufnahme pausieren und alte Vorgänge über den bisherigen Schlüssel abschließen. Bei ungelösten Teilen die Umschaltung anhalten. Die Aufbewahrungsfrist von Telegram überwachen.
4. **Wechseln.** Bisherigen Poller stoppen, Zuordnung und Offset prüfen und den gekoppelten Betrieb einmalig aktivieren. Doppelbetrieb ausschließen.
5. **Abnehmen.** Mit Testkunde Versand, Antwort und Beleg prüfen. Zähler vergleichen. Alten Zugang erst nach Abschluss gemäß vereinbarter Rückfallregel entziehen.

**Rückweg.** Vor neuen Eingängen und externen Aktionen kann der alte Betrieb nach Abschalten der neuen Instanz wieder anlaufen. Danach zuerst Ereignisse, Offsets und Belege abgleichen. Bei ungeklärtem Zustand beide Sender gestoppt lassen. Ein Backup allein beweist keinen aktuellen Versandstand.

**Abnahme C.** Migration an jeder Schrittgrenze unterbrechen und wiederaufnehmen. Bei drei Antwortteilen den zweiten Teil als ungewiss simulieren. Teil eins bleibt bestätigt, Teil drei wartet. Ein gleichzeitig aktiver gewöhnlicher API-Client behält seine eigenen Limits, Ergebnisse und Bestätigungen.

## 5. Lieferung D · Kontrollierte Übernahme

Vor Implementierung einen eigenen Entwurf für Ausfälle, Quorum und Vault-Freigaben prüfen. Das bestehende Abstimmungsverfahren für Mitglieder allein belegt keine exklusive Betriebsberechtigung.

### D1 · Zeitlich begrenzte Berechtigung pro Bot

- [ ] Die DAO genehmigt geeignete Maschinen und Regeln. Ein technisches Quorum erteilt genau einer Bridge eine befristete Berechtigung. Vergabe, Verlängerung, Entzug und Wiederanlauf getrennt spezifizieren.
- [ ] Vorab über dauerhaften Vergabestand, sich überschneidende Quoren, Mitgliederwechsel, Zeitabweichungen, Sicherheitsabstand beim Ablauf und Ablehnung alter Berechtigungsstände entscheiden.
- [ ] Vor jedem aktiven Abruf und Versand prüfen. Bei abgelaufener Berechtigung keine Telegram-Updates konsumieren. Ein aktueller Kontaktzeitpunkt allein berechtigt zu keiner Aktion.

### D2 · Replikation und Weiterleitung

- [ ] Zuerst einen gemeinsamen Consulate-Endpunkt nutzen. Für getrennte Endpunkte anschließend verschlüsselte Pakete mit Größenlimit, Ablauf und Rückstau über das bestehende Netz weiterleiten. Pakete aus Chain und Backups ausschließen.
- [ ] Nur dauerhaft bestätigte Kopien zählen. Die Quelle bleibt bis zur Bestätigung des Ziels zuständig. Zielwert drei Kopien einschließlich Original, vorgeschlagenes Minimum eins. Das verbleibende Verlustrisiko bei einer Kopie anzeigen.
- [ ] Eingangszustand, bestätigte Offsets und ungeklärte Versuche abgleichen. Die maßgebliche Aktionsliste bleibt beim Consulate. Verspätete Replikate einer gesperrten Generation ablehnen.

### D3 · Vault für Maschinen

- [ ] Pro Operation entscheiden, ob Vault eine erlaubte Verwendung vermittelt oder einen Wert zeitlich begrenzt an die aktive Maschine freigibt. Die bisherigen persönlichen Einlagen und Leserrechte unverändert erhalten.
- [ ] Richtlinie, Freigabequorum, Nachweis der aktuellen Berechtigung, Ausfallverhalten, Audit und Wiederherstellung vor Freigabe vereinbaren. Keine nutzbaren Zugangsdaten an die Reserve ausgeben.
- [ ] Den Umgang mit zuvor ausgegebenen, beim Anbieter noch gültigen Zugangsdaten festlegen. Falls die alte Maschine weiterhin senden könnte, automatischen Wechsel bis zum Nachweis des Entzugs oder der erforderlichen Rotation sperren.

**Abnahme D.** Netztrennung während der Verlängerung, Rückkehr der alten Maschine, Neustart eines Quorumteilnehmers, erschöpftes Relay, Ausfall des Vault-Quorums und Absturz unmittelbar nach Anbieterannahme einzeln simulieren. Jeder Lauf weist aktive Maschine, letzte gültige Berechtigung, Kopienzahl und Ergebnis je Aktion aus. Ohne eindeutige Zuständigkeit bleibt der Versand angehalten.

## 6. Lieferung E · Anbieter und Betrieb

- [ ] Telegram und Matrix gegen dieselben Beispiele prüfen. Für Teams, Discord und E-Mail anschließend Mandant, Kanal, Thread, Zielbindung, Limits und Wiederholbarkeit getrennt dokumentieren.
- [ ] Die Schnittmenge der genehmigten und von allen zugelassenen Bridges unterstützten Funktionen bilden. Bei Versionsabweichung keine stillschweigende Umwandlung einer genehmigten Aktion zulassen.
- [ ] Vor Anhängen und interaktiven Aktionen über Größenlimits, Anzeige vor der Abstimmung, Prüfung, Aufbewahrung und Löschung entscheiden.
- [ ] Pro Bridge bis zu drei lokale Statusaufnahmen je Knoten vorsehen. Quelle, Alter, Erreichbarkeit, Rückstau, Replikationszustand und Fehlerkategorie anzeigen. Die vierte Aufnahme ersetzt die älteste. Keine Kundeninhalte oder Hostdetails übernehmen.
- [ ] Bei Lasttests klassische und gekoppelte Clients parallel betreiben. Wartezeiten, Speicherbedarf und Fortschritt kleiner Warteschlangen messen. Plattformpakete und Messenger-Bibliotheken bleiben bei MoltBridge.

## 7. Reihenfolge der Änderungen im Repository

| Paket | Einstieg in den Code | Nachweis vor Abschluss |
|---|---|---|
| A1 | `molt-core/src/consulate/client.rs`, `molt-engine/src/check`, `molt-mcp/src/external` | Lokale Auskunft und tatsächliche Sichtbarkeit stimmen überein |
| B1–B2 | `molt-core/src/consulate.rs`, `molt-engine/src/chain/consulate.rs`, `molt-storage` | Alte Daten laden, Kopplung einmalig, Entzug wirksam |
| B3–B4 | `molt-engine/src/consulate`, `molt-engine/src/ext_store`, `molt-mcp/src/external` | Zwei Endpunkte, konkurrierende Einlösung, faire Limits |
| C1–C3 | `molt-engine`, `molt-mcp/src/consulate.rs`, `molt-ui`, `molt-ui-window` | Gemeinsame Befehle, Teilzustellung, Migration und Rückweg |
| D1–D3 | `molt-engine`, `molt-storage`, `molt-net`, `molt-vault` | Ausfallmatrix und geprüfte Betriebsfreigabe |
| E | Anbieterunabhängige Verträge und Integrationstests beider Projekte | Zweiter Messenger und Lastbericht |

Alle Pfade in der Tabelle liegen unter `crates/`. Vor jedem Paket die gültige Spezifikation und vorhandene Implementierungen prüfen. Für neue Mechanismen Bibliotheken und Referenzimplementierungen samt Wartung, Lizenz und Abhängigkeiten bewerten. Die Entscheidung vor der Implementierung dokumentieren.

### Erste gemeinsame Entscheidungen

1. Welche lokale Aussage darf der Knoten zur Textprüfung garantieren und wie weist der Betreiber den Zustand weiterer Knoten nach?
2. Welche Mindestversionen müssen die beteiligten Knoten unterstützen, bevor eine DAO neue Beschlüsse aktivieren darf?
3. Welche Identitäten und Ablaufdaten gehören in den dauerhaften Beschluss, welche ausschließlich in befristete Speicher?
4. Wie bleibt die Einlösung einer Einladung bei getrennten Endpunkten eindeutig und wie lange müssen Duplikate nach einem Restore erkennbar bleiben?
5. Welche Anbieter erlauben nach Entzug tatsächlich einen sicheren automatischen Wechsel?

**Erster umsetzbarer Schritt.** Für A1 gemeinsam die Antworten und Fehlerfälle festlegen. Dann in MoltRepublic einen zunächst fehlschlagenden Vertragstest und in MoltBridge die passende Gegenprobe schreiben. Erst danach die Route ergänzen. Pro Lieferung die getesteten Revisionen beider Projekte, ausgelassene Szenarien und verbleibende Grenzen festhalten. Bei Teillieferung den ausgeführten Plan gemäß Projektkonvention archivieren und nur die offenen Punkte in `docs/` weiterführen.
