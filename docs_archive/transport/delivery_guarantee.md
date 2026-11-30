# Konzept: Zustellgarantie für Mesh-Nachrichten (at-least-once, Ende-zu-Ende)

> **Scope note (2026-07-30, etappe N-demo):** the SMP transport was removed in
> the Nostr transport replacement (`docs_archive/transport/nostr_transport_marmot.md`).
> The delivery-guarantee CORE this document designs — `AcceptedWindow` dedup,
> `MESH_ACK_TAG` frames, the log-position acked floor, rewind-resend with
> fresh encryptions, the live-ratchet persist, G7 in-order delivery (§3,
> §4.1–4.8, §9) — stays load-bearing over the loopback transport and will
> carry the Nostr runtime in N5. The §4.9 V1/V8 fixes ALSO survive: they live
> in the mesh-extension path (`net.rs`), which stays live for recovery until
> N4/N5, and the hard-kill keystone (§5 item 8) still runs over the loopback
> `expire_queue` seam. Historical are only the SMP-specific triggers: the
> Stage-B/rotate rebuild machinery and the server-queue mechanics behind the
> V1/V2-rotation/V8 loss paths in §2, replaced by the relay equivalents in N5.

Status: **GEBAUT + REVIEWED 2026-07-28, E1–E7 auf master** (E7: zwei
unabhängige adversariale Review-Läufe, 7 Findings gefixt — §8). Umsetzungs-Verfeinerungen gegenüber
dem Erstentwurf sind inline markiert („BUILT, verfeinert"); die wichtigsten:
ACK-Konsumption im Supervisor statt per Command (§4.3), Dup-getriggerte
Re-ACKs statt Keepalive-Huckepack (§4.3), und der Live-Ratchet-Persist
(MLS_PERSIST_SECS=10) hängt an `record()` UND am Presence-Tick — der Tick
allein ist ein 30-s-Beat, ein Hard-Kill dazwischen hätte den Ratchet um einen
ganzen Burst regressiert. E2E-Keystones:
`crates/molt-engine/tests/delivery_guarantee.rs` (Clean-Close- und
Hard-Kill-Variante, beide als echte Pins verifiziert: rot ohne
Rewind/Persist, grün mit).

Ursprünglich: BESCHLOSSEN 2026-07-28 (User-Auftrag im 3-Node-Livetest, Nodes
`classic`/`dark`/`brutal`): *„Ich will eine Garantie, dass alle Nachrichten an
alle verschickt werden — Chatnachrichten sollen gequeued werden und dann an den
jeweiligen Client geschickt, sobald er wieder erreichbar ist. Das gilt für alle
Arten von Nachrichten, auch Vote-Proposals, Votes etc. — generell immer für
alle Nachrichten."* Ausführungsreif, test-first. Vorher lesen:
`docs_archive/transport/mesh/stage_b.md`, `docs_archive/transport/mesh/mesh_selfheal.md`,
`docs_archive/transport/mesh/mesh_rotation_trackc.md`, `docs_archive/chain/log_compaction.md` und den
Transport-Abschnitt in `CLAUDE.md` — dieses Konzept baut direkt auf deren
Maschinerie und ändert **nichts** an Ritual, Chain oder Roster.

## 0. Auftrag, Produktentscheidung, Abgrenzung

**Garantie (neu):** Jedes Wire-Event, das ein Mitglied authored (Chat,
Reaktionen, Deletes, ChatRead, FileRemoved, Proposed/Approved/Declined,
Committed, Checkpoint-Gossip — alles in `crosses_wire`,
`molt-engine/src/net.rs:495`), erreicht **jeden aktuellen Sitz** der Republik
mindestens einmal (at-least-once, Empfänger dedupliziert), solange der
Empfänger innerhalb des **Garantie-Horizonts** zurückkehrt. Der Horizont ist
die bestehende WP4a-Peer-Karenz (2 × Retention-Window, Default 14 Tage,
`peers_holding_the_log` in `compaction.rs`) — dieselbe Grenze, die schon
heute bestimmt, wie lange ein abwesender Peer den Log hält. Seit 2026-10-11
(Audit #32, `log_compaction.md` F4b) gilt sie auch für einen Peer, der in
Kontakt ist, aber nicht ackt: bewegt sich sein acked floor 2 × Retention-Window
lang nicht, hält er den Log nicht mehr, und die Garantie endet für den Teil
unter dem Floor. Jenseits davon gilt weiterhin die ehrliche Lücke (bounded
storage schlägt unbounded Queue).

**Was das NICHT umkehrt:** `chat_bus.md` Q4 („kein History-Backfill") bleibt
für **Total-Verlust-Rejoiner** (Recovery-Ritual, neues Gerät) bestehen: die
Garantie ist *Sender-seitig* — jeder Sender liefert seine **eigenen**
unbestätigten Events nach. Niemand rekonstruiert fremde Historie, nichts wird
über Dritte relayed, ACKs landen nie im Log. Ein Recovery-Rejoiner bekommt wie
bisher Chain, aber keine fremde Chat-Historie; was Peers ihm aber noch
**schulden** (deren unbestätigte eigene Events innerhalb des Horizonts),
bekommt er nach dem Re-Key nachgeliefert, soweit die neuen Epochen-Schlüssel
das Entschlüsseln erlauben (Resends werden ohnehin frisch verschlüsselt, §4.5).

## 1. Ist-Zustand: was schon trägt, mit Ankern

- **Die Outbox ist bereits eine persistente Per-Peer-Queue.** Der
  verschlüsselte Workspace-Log IST das Sendejournal (`StorageLog`,
  `molt-engine/src/net.rs:441-457`); pro Peer läuft ein `outbox_task`
  (`molt-net/src/supervisor.rs:658-713`), der ab persistiertem Cursor
  (`TransportState.outbound`, `molt-core/src/lib.rs:1466`) liest und **eigene**
  Events (`env.by == me`, supervisor.rs:694) sendet. Transportfehler werden
  endlos mit Jitter-Backoff retried (`send_one`, supervisor.rs:786-820) —
  auf dieser Ebene geht nichts verloren.
- **SMP-Queues sind serverseitig store-and-forward**: ein Peer, der offline
  ist, dessen Queue aber lebt, bekommt alles beim Resubscribe (Stage B).
- **Der Cursor rückt bei Server-Accept vor** (`advance_outbound`,
  supervisor.rs:704, 837-852) — „der Server hat's" ist NICHT „der Peer hat's".
  Das ist die Wurzel der strukturellen Verluste (§2 V2/V3).
- **Empfangsseitig gibt es auf dem MLS-Pfad keine per-Sender-Buchführung**:
  `env.seq` des Senders wird nie gelesen, `TransportState.inbound` nie
  fortgeschrieben (supervisor.rs:1222-1232, der `continue` bei :1303);
  Ordnung ist „MLS's job". Dedup existiert nur pro Event-Art (Chat per
  `MessageId`, net.rs:1007-1029; MeshAnnounce per Nonce, net.rs:1190-1201) —
  Reaktionen/Votes verlassen sich auf idempotente Applier.
- **MLS-Fenster sind unkonfigurierte OpenMLS-Defaults**: `out_of_order_tolerance
  = 5`, `maximum_forward_distance = 1000`, `max_past_epochs = 0`
  (`molt-net/src/mls.rs:179-191`, :306; openmls 0.8.1 Defaults).
- **Ciphertext-Cache**: ein MLS-Ciphertext pro Log-Seq, geteilt über alle
  Peers, nie evicted, Lebensdauer = eine Supervisor-Inkarnation
  (supervisor.rs:57, 97-116; `MlsChannel::from_shared` beginnt leer).
- **msg_id ist auf `(me, peer, log_seq)` gekeyt** (supervisor.rs:745) — ein
  Resend trägt dieselbe id wie das Original.
- **Teardown = Abort**: `teardown_net` droppt das `JoinSet` (supervisor.rs:598),
  Cursor-Fortschritt des laufenden Batches geht verloren → nächste Inkarnation
  resendet ab Cursor (Dups, kein Verlust — der Empfänger-Dedup muss das aber
  wirklich tragen, §2 V4).

## 2. Verlustpfade (alle verifiziert, mit Ankern)

- **V1 — Cooldown-Burn beim Rotate-Broadcast** *(der Live-Log vom 2026-07-27)*:
  `spawn_mesh_extension` stempelt den 60-s-Cooldown (`mesh_extension_at.insert`,
  net.rs:1572) BEVOR `send_targets` prüft, ob der Announce überhaupt eine Queue
  für uns trägt (net.rs:1578). Ein Stage-3-Rotate-Announce wird an ALLE
  gebroadcastet (net.rs:1182-1216), trägt aber nur Queues für den einen
  Ziel-Peer. Folge: brutals Announce-für-dark verbrennt bei classic den Slot
  („carries no usable queue"), brutals Announce-für-classic 300 ms später wird
  „inside the cooldown" verworfen, classic adoptiert nie, brutals Rotate läuft
  in den 20-s-Timeout, die Leg bleibt pro Zyklus ≥ 60 s länger taub — und in
  diesem Fenster füttert classic brutals tote Queue.
- **V2 — Accepted ≠ Delivered + Rotation verwaist Queues**: Eine Queue, die
  serverseitig lebt, deren Subscriber aber taub ist, frisst SENDs (Cursor
  rückt vor). Rotiert der Peer danach auf frische Queues, wird die alte Leg
  nur aus dem Mesh-Vec entfernt (net.rs:1719-1721), ihr Inhalt ist weg — der
  Sender hält alles für zugestellt. (Die alten Queues werden außerdem nie
  serverseitig gelöscht — Leak, V8.)
- **V3 — Empfänger-Discard wird geackt**: Jeder MLS-Decrypt-Fehler (Replay,
  > 5 hinter dem Ratchet, > 1000 voraus, falsche/ältere Epoche wegen
  `max_past_epochs = 0`) wird klassifiziert als `Discard` → `warn` +
  Prozess-Zähler → **`ack_all`** (supervisor.rs:1293-1301, 941-944). Für den
  Transport ist die Nachricht damit zugestellt; sie ist endgültig weg.
  Konkret verlustträchtig: App-Nachricht der Epoche N trifft ein, nachdem der
  Commit auf N+1 (über eine andere Leg) schon gemerged ist.
- **V4 — msg_id-Dedup verschluckt Resends**: Resend nach Rebuild = frische
  Verschlüsselung, aber DIESELBE msg_id (seq-gekeyt). Steht die id noch im
  256er-`completed`-Ring des Reassemblers (`chunk.rs:165-167, 38`), wird der
  Resend **ungelesen weggeackt** — auch wenn der Erst-Decrypt fehlschlug (V3).
  Resend-Heilung und V3 blockieren sich also gegenseitig.
- **V5 — Forward-Fenster bricht die Leg dauerhaft**: > 1000 eigene Nachrichten
  während eine Leg taub ist (der Sender-Ratchet läuft ja weiter, ein Advance
  pro Log-Seq) → nach der Heilung liegt der Sprung über
  `maximum_forward_distance` → jeder weitere Frame wird discarded (und per V3
  geackt) → die Leg konvergiert nie wieder.
- **V6 — Pruning-Horizont schreibt still ab**: Fällt ein Peer aus der
  2×-Karenz, ignoriert `compact_once` seinen Cursor (`molt-storage/src/
  lib.rs:2381-2391`), Segmente droppen, `read_log_from` überspringt den
  Bereich **stumm** (lib.rs:1383-1423), der Cursor springt auf den ersten
  überlebenden Seq. Bereits dokumentiert-akzeptiert (log_compaction.md:471) —
  wird zum expliziten Garantie-Horizont (§0), aber das Gate muss künftig auf
  dem ACK-Stand stehen, nicht auf dem Sende-Cursor (§4.9).
- **V7 — Lokale Skips advancen trotzdem**: schlägt Encrypt/Chunk/Wrap lokal
  fehl, wird der Seq übersprungen, der Log-Cursor rückt am Batch-Ende trotzdem
  vor (supervisor.rs:689-704) — für diesen Peer dauerhaft weg. Pathologisch
  (kaputter Ratchet), aber die Resend-Schleife (§4.4) heilt ihn jetzt gratis:
  unbestätigt bleibt unbestätigt, der nächste Durchlauf versucht es erneut.
- **V8 — Queue-Leak bei Rotation/Extension**: ersetzte Legs hinterlassen ihre
  N Queues auf dem Server bis zum Idle-Expiry; `delete_queue` wird nur auf
  Fehlerpfaden frisch geminteter Queues gerufen (net.rs:1610-1618, 1816-1827,
  1898). Kein Nachrichtenverlust (die ACK-Mechanik deckt den Inhalt), aber
  Hygiene + Server-Müll.

## 3. Zielinvarianten (testbar, nummeriert)

- **G1 (at-least-once):** Jedes eigene Wire-Event erreicht jeden aktuellen
  Sitz, der innerhalb des Horizonts wieder erreichbar wird — über Taubheit,
  Rotation, Reopen, Hard-Kill des Senders, Epochen-Wechsel hinweg.
- **G2 (exactly-once-Wirkung):** Resends/Fan-out-Kopien verändern den
  Workspace-Zustand nie doppelt: Envelope-Dedup per `(Sender, env.seq)` im
  Empfangsfenster, zusätzlich zu den bestehenden Art-Dedups.
- **G3 (zugestellt = Engine hat akzeptiert):** Der ACK-Stand eines Peers
  bewegt sich nur, wenn dessen **Engine** das Envelope nach Generation- und
  Roster-Gate angenommen hat — nie durch Server-Accept, nie durch
  Transport-Ack, nie durch einen Discard.
- **G4 (kein stiller Verlust):** Jeder Pfad, der eine Nachricht endgültig
  aufgibt (Horizont, Attempt-Cap, Roster-Rauswurf), tut das **laut** (WARN +
  Session-Notice), nie durch stilles Cursor-Vorrücken.
- **G5 (Additivität):** Alt-Knoten bleiben funktionsfähig: neue
  `TransportState`-Felder serde-additiv, der ACK-Frame ist ein neuer
  Control-Tag, den Alt-Knoten als Discard warnen-und-droppen; kein
  Datenpfad-Wire-Format ändert sich. Die Garantie greift erst, wenn beide
  Seiten das Update haben — vorher exakt heutiges Verhalten.
- **G7 (in-order, nachgerüstet 2026-07-28 aus der Live-Evaluation):** Die
  Events EINES Senders werden bei jedem Empfänger in Sende-Reihenfolge
  sichtbar — ein nachgelieferter Vorgänger erscheint nie NACH seinem
  Nachfolger. Reihenfolge über Sender hinweg bleibt wie bisher unversprochen.
- **G6 (bounded):** Alle neuen Zustände sind beschränkt: Empfangsfenster W
  Bits/Peer, Resend-Backoff gedeckelt, Cache-Eviction unter dem Min-ACK,
  Horizont = Karenz. Keine unbounded Queues, keine unbounded Maps.

## 4. Design

### 4.1 Überblick

Drei Cursor-Ebenen pro Richtung einer Leg:

```
Sender:    log ──► sent-Cursor (heute: outbound.log_seq, Server-Accept)
                └► acked-Floor (NEU: alles ≤ floor ist Engine-bestätigt)
Empfänger: accepted-Window pro Sender (NEU: high + W-Bitmap über Log-Seqs)
                └── dient ZUGLEICH als Envelope-Dedup (G2) und ACK-Quelle
```

Der Empfänger meldet sein Fenster periodisch als MLS-Control-Frame zurück
(§4.3). Der Sender rechnet daraus seinen `acked`-Stand, rewindet bei jeder
Leg-Neuetablierung auf den Floor und resendet unbestätigte eigene Seqs mit
**frischer Verschlüsselung und frischer msg_id** (§4.4/4.5). Discards bleiben
unbestätigt und werden dadurch geheilt statt beerdigt.

### 4.2 Accept-Punkt & Empfangsfenster (Empfänger)

**Accept-Punkt** ist `cmd_net_delivered` NACH dem Generation-Gate
(net.rs:969-972) und dem Roster-/Impersonations-Gate (net.rs:973-984), VOR dem
Art-spezifischen Arm: dort gilt „die Engine hat das Envelope authentifiziert
angenommen" — auch für Arten, die der Arm danach bewusst ignoriert
(Fall-through net.rs:1239) oder art-dedupliziert: Ignorieren ist Semantik,
nicht Transportverlust. Ein Generation-Drop (alte Mesh-Inkarnation) markiert
NICHT — das Envelope kommt per Resend wieder. Ein Roster-Drop markiert NICHT
(der Sender läuft in den Attempt-Cap, G4 — ein entfernte Sitz ist kein
Zustellziel mehr, §4.4).

**Fensterzustand** pro Sender S (im Engine-State, persistiert §4.7):

```rust
/// molt-core: additiv in TransportState
pub struct AcceptedWindow {
    pub high: u64,          // höchster akzeptierter env.seq von S
    pub bits: Vec<u64>,     // W=1024 Bits: seq high-1 … high-W (1 = akzeptiert)
}
```

Update bei Accept von seq s: s > high → Fenster nach oben schieben (Bits
rutschen, high = s); s ≤ high ∧ Bit gesetzt → **Duplikat, Envelope droppen**
(G2 — vor jedem Art-Arm); s ≤ high-W → unterhalb des Fensters: als Duplikat
behandeln (konservativ; ein legitimer Erst-Empfang so tief unterm High ist
mit Resend-Kadenz + Near-in-order praktisch ausgeschlossen, und die Art-Dedups
fangen Chat/Announce zusätzlich). Wichtig: die Bits sind über den
**Log-Seq-Raum des Senders** (der eigene Seqs nur sparse enthält — fremde
Events, Non-Wire-Events dazwischen); Nullbits sind darum NICHT automatisch
Verluste — nur der Sender kann sie gegen seine Sent-Menge diffen (§4.4).

### 4.3 Der ACK-Frame

Neuer NUL-präfixierter Control-Tag neben Keepalive/Probe
(`molt-net/src/lib.rs:77`):

```rust
pub const MESH_ACK_TAG: &[u8] = b"\x00molt-mesh-ack-v1";
// Frame-Plaintext: MESH_ACK_TAG ‖ serde_json(AckPayload)
pub struct AckPayload { pub high: u64, pub bits: Vec<u64> }  // = AcceptedWindow
```

- MLS-App-Message auf der bestehenden Leg, gesendet wie ein Keepalive
  (`send_ping`-Muster, net.rs:2555) — pro Paar, nie geloggt, nie relayed.
- Der Payload beschreibt IMMER „was ich von DIR (dem Leg-Peer) akzeptiert
  habe" — pairwise, kein Map-over-Members nötig.
- **Kadenz (BUILT, verfeinert):** (a) debounced nach JEDER Zustellung —
  frisch ODER Duplikat (`ACK_DEBOUNCE_SECS = 3`, ein Frame pro Burst): ein
  Dup heißt „mein voriges ACK ist verloren/spät" — das Re-ACK ist es, was
  die Resend-Schleife des Senders beendet, darum braucht es KEINEN
  periodischen ACK; (b) sofort-fällig bei Leg-up (Flush auf dem nächsten
  Presence-Tick), damit ein rewindender Peer seinen Resend-Umfang trimmt,
  bevor die Resends fließen. Das ursprünglich skizzierte Keepalive-Huckepack
  ist GESTRICHEN: es hätte im Mixed-Mesh das Queue-Warming der Alt-Knoten
  ersetzt (die den ACK-Tag discarden) und so falsche Deaf-Alarme erzeugt.
- **Konsumption (BUILT, verfeinert): im SUPERVISOR, nicht in der Engine.**
  Decode-Arm `strip_prefix(MESH_ACK_TAG)` → `MlsDecode::Ack(from, window)`;
  der Recv-Loop pinnt `from == leg-Peer`, stempelt Presence, liest den
  eigenen Log ab dem alten Floor (`OutboxLog::read_from` — der Supervisor
  besitzt Log UND Cursor) und advanct `outbound[peer].acked_floor`
  monoton (`advance_acked_floor`/`record_acked`, supervisor.rs). KEIN neues
  `Command`, Co-Equality unberührt; ein regressiertes ACK kann den Floor
  nie zurückziehen (kein Resend-Sturm bestätigter Historie).
- Alt-Knoten: unbekannter Plaintext → `Discard`-Warnung, geackt — harmlos
  (G5); der Alt-Sender resendet nichts, verhält sich exakt wie heute.

### 4.4 Sender: Floor, Rewind, Resend

**Zustand** (additiv an `OutboundCursor`, molt-core/src/lib.rs:1388):

```rust
pub struct OutboundCursor {
    pub log_seq: u64,                     // wie heute: sent (Server-Accept)
    pub wire_seq: u64,                    // wie heute (Plaintext-Pfad)
    #[serde(default)] pub acked_floor: u64,   // alles Eigene ≤ floor bestätigt
    #[serde(default)] pub resend_epoch: u32,  // msg_id-Salz, ++ pro Rewind
}
```

Bei `NetAckReceived`: Sent-Menge des Bereichs `(acked_floor, sent]` aus dem
Log lesen (eigene Seqs, `MlsCommit`-Bodies ausgenommen — §4.5), gegen
`high`+`bits` diffen, `acked_floor` = größtes f, sodass jede eigene gesendete
Seq ≤ f bestätigt ist. Seqs unterhalb `high−W` ohne Bit gelten als bestätigt
(Fenster-Aging, G6 — W ist groß gegen die Resend-Kadenz).

**Rewind-Regel (der Kern):** Bei JEDEM Supervisor-Build für Peer P (Reopen,
Rotate-Adopt `cmd_net_mesh_extended`, Extension, Recovery-Fold) wird
`outbound[P].log_seq` auf `acked_floor` zurückgesetzt und `resend_epoch`
inkrementiert — die Outbox liest dann von selbst ab Floor+1 und sendet den
unbestätigten Schwanz erneut (dieselbe Schleife wie heute, supervisor.rs:684).
Das macht jede Heilung selbst-nachliefernd, ohne zweiten Sendepfad.

**Periodischer Resend** (heilt V3-Discards bei GESUNDER Leg): ein Tick auf dem
bestehenden Presence-Tick (wie `rotate_deaf_legs`, net.rs:2454): wenn für P
`sent > acked_floor` länger als `RESEND_AFTER_SECS = 30` ohne ACK-Fortschritt
UND die Leg up ist → Rewind wie oben. Backoff pro Peer verdoppelt sich ohne
Fortschritt (Cap `RESEND_MAX_BACKOFF_SECS = 600`), reset bei Floor-Fortschritt.
Leg down/Peer offline → KEIN Resend-Tick (die Outbox hängt ohnehin im
send_one-Backoff; der Rebuild-Rewind deckt die Heilung).

**Attempt-Cap (G4):** bleibt eine konkrete Seq über `RESEND_GIVEUP_EPOCHS = 8`
Rewinds unbestätigt, WARN mit Seq+Peer und Session-Notice
(`zustellung-haengt:<peer>`); weiter versuchen im Max-Backoff (die Garantie
gibt nie still auf — endgültig beendet nur der Horizont §0 oder ein
Membership-Rauswurf des Peers: entfernte Sitze werden aus `outbound`/
Resend-Betrachtung gestrichen, wenn die Chain die Membership-Änderung
appliziert).

### 4.5 msg_id, Ciphertext-Cache, MlsCommit

- **msg_id** wird `resend_epoch`-abhängig: `msg_id(me, peer, seq, epoch)`
  (epoch 0 ⇒ byte-identisch zu heute — Kompat G5; Implementierung: bestehende
  Ableitung, bei epoch > 0 zusätzliches Salz). Fan-out-Kopien EINER Runde
  teilen die id (Ring-Dedup fängt Kopien), ein Rewind bekommt frische ids
  (Ring-Dedup kann Resends nicht mehr verschlucken — V4 tot). Echte
  inhaltliche Dups fängt das Empfangsfenster (G2).
- **Cache**: bei Rewind für P werden die Cache-Einträge des Bereichs
  `(floor, sent_P]` evicted → Resends sind IMMER frische Verschlüsselungen an
  der aktuellen Ratchet-Position/Epoche (heilt V3-Epoche-Fälle und macht
  MLS-Replay-Rejects für Resends unmöglich). Zusätzlich globale Eviction:
  Einträge ≤ min(acked_floor über alle Peers) fliegen (endlich beschränkter
  Cache — heutiges „grows with in-flight" ist damit auch behoben).
- **MlsCommit ist ack-exempt**: sein Frame ist die rohen Commit-Bytes
  (supervisor.rs:106-110), der Empfänger konsumiert ihn im Supervisor
  (EpochAdvanced), ein Envelope erreicht die Engine nie → kann nie bestätigt
  werden. Der Sender überspringt Commit-Seqs beim Floor-Diff und beim Resend.
  Verlust-Modell für Commits bleibt MLS/Recovery (ein Peer, der einen Commit
  verpasst, ist Epochen-detached und läuft in die bestehende
  Recovery-Maschinerie — nicht Aufgabe dieser Garantie).

### 4.6 MLS-Fensterkonfiguration (V5)

`SenderRatchetConfiguration` EXPLIZIT setzen (Create- UND Join-Config,
mls.rs:179-191/:306): `out_of_order_tolerance = 5` (wie Default; Fan-out ist
per-Runde, Skew klein), `maximum_forward_distance = 100_000` (Forward-Skip
kostet nur Kettenableitung, keine Speicherung; 1000 ist gegen einen
14-Tage-Horizont grob zu klein). `max_past_epochs` bleibt 0 (Forward Secrecy;
Epochen-Discards heilt jetzt der Resend, nicht ein Schlüssel-Archiv).

### 4.7 Persistenz & Additivität

- `TransportState` (molt-core/src/lib.rs:1460): NEU
  `#[serde(default)] accepted: BTreeMap<MemberId, AcceptedWindow>`;
  `OutboundCursor` wie §4.4. Alte Dateien lesen sich mit Defaults (floor 0,
  epoch 0, leeres accepted) — Verhalten wie heute, bis ACKs fließen.
- Schreibwege wie gehabt: `SaveTransport` merged künftig `outbound`, `inbound`
  UND `accepted` (molt-storage/src/lib.rs:2479-2499); `MergeCrypto`
  unverändert. Fire-and-forget-Semantik bleibt: eine verlorene
  Fenster-Persistierung regressiert `accepted` → der Peer resendet → das
  Fenster dedupliziert erneut aufgebautes; nicht-idempotente Art-Applier sind
  im Regressionsfenster theoretisch doppelt anwendbar — akzeptiertes
  Restrisiko (klein: Debounce-Sekunden), dokumentiert hier.
- Der ACK-Stand des SENDERS (`acked_floor`) regressiert bei verlorener
  Persistierung nur nach unten → mehr Resend, nie Verlust.

### 4.8 Kompatibilität Alt ↔ Neu

| Konstellation | Verhalten |
|---|---|
| neu → alt | Alt discardet ACK-Frames (warn); Neu-Sender bekommt nie ACKs, `acked_floor` bleibt 0 → Rewinds resenden ab 0? NEIN: ohne jemals ein ACK von P gesehen zu haben (`accepted`-Gegenstelle unbekannt), bleibt der Rewind auf dem heutigen Verhalten (`log_seq` unangetastet). Erst das ERSTE ACK von P aktiviert Floor-Semantik für P. |
| alt → neu | Neu ackt brav, Alt ignoriert (kennt den Tag nicht → Discard-warn) — heutiges Verhalten. |
| neu → neu | volle Garantie. |

Das „erst ab erstem ACK"-Gate (`ack_seen: bool` transient pro Peer, abgeleitet
aus `accepted_floor > 0 ∨ ACK empfangen diese Session`) verhindert, dass ein
Mixed-Mesh Alt-Peers mit Resend-Stürmen ab Seq 0 flutet.

### 4.9 Flankierende Fixes

- **V1-Fix:** `mesh_extension_at.insert` erst NACH erfolgreichem
  `send_targets` (net.rs:1572→hinter :1584); der „carries no usable
  queue"-Fall eines genonceten Relay-Announces wird `debug!` statt `warn!`
  (erwarteter Fall: Broadcast trifft Nicht-Adressaten). Der Cooldown schützt
  weiterhin das Teure (Queue-Mint + Rebuild) — genau das passiert im
  No-Queue-Fall ja nie.
- **V8-Fix:** in `cmd_net_mesh_extended` nach erfolgreichem Rebuild die
  rcv-Queues der ERSETZTEN Leg best-effort `delete_queue`n (spawn, Fehler nur
  loggen — es sind unsere eigenen Queues; Inhalt ist durch Rewind gedeckt).
- **Pruning-Gate auf ACK-Stand (V6):** `compact_once` nimmt für haltende
  Peers künftig `min(outbound[peer].acked_floor.max(bekanntes log_seq-Minimum))`
  — konkret: der Floor-Kandidat pro Peer ist `acked_floor` falls je ein ACK
  gesehen (sonst wie heute `log_seq`); unbestätigter Schwanz bleibt dadurch
  segmentweise erhalten, bis der Peer bestätigt oder aus der Karenz fällt.
  Der Horizont selbst (2×Retention) bleibt unverändert; seit 2026-10-11
  zählt er auch ab dem letzten ACK-Fortschritt (F4b, §0).

### 4.10 Bewusste Nicht-Ziele

- Kein Relay über Dritte, kein Gossip-Repair — die Sender-Outbox ist die
  einzige Wahrheit über eigene Events.
- ACKs/Fenster erscheinen NIE im Event-Log (kein Log-Wachstum, keine
  Chain-Berührung, `crosses_wire` unverändert).
- Kein Ordering-Versprechen über Sender hinweg (wie bisher: konvergente
  Anwendung, ids statt Indizes).
- Keine Änderung an Ritual, Chain-Verify, Roster-Bytes, Recovery.
- Plaintext-/Demo-Pfad (WireFrame + wire_seq) bleibt unangetastet — die
  Garantie gilt dem realen MLS-Mesh.

## 5. Teststrategie (TDD — rot vor Code)

Reihenfolge = Etappenreihenfolge §6. Loopback bekommt zwei Test-Hebel im Hub:
`kill_queue(id)` (simuliert Server-Expiry: SENDs schlagen fehl) und
`mute_queue(id)` (Queue akzeptiert, liefert aber nicht mehr — simuliert die
taube Subscription). Beide nur unter `#[cfg(any(test, feature = "test-hooks"))]`.

1. **V1 (unit, engine):** Rotate-Announce ohne eigene Queue verbrennt den
   Cooldown nicht: erst Announce-für-anderen, dann Announce-für-uns im selben
   Fenster → Extension läuft an (heute rot).
2. **Fenster-Mechanik (unit, core/engine):** AcceptedWindow shift/dup/aging;
   Envelope-Dup wird vor dem Art-Arm gedroppt; Accept nach Roster-Gate zählt,
   Generation-Drop zählt nicht.
3. **ACK-Roundtrip (unit, supervisor):** Ack-Frame decode → Sink; Alt-Pfad:
   unbekannter Tag discardet wie bisher (Kompat-Pin).
4. **Floor-Diff (unit):** sparse eigene Seqs + Commit-Exempt + Fenster-Aging →
   korrekter `acked_floor`; kein Floor-Fortschritt ohne ACK (`ack_seen`-Gate).
5. **Rewind + frische msg_id (unit, supervisor):** Rewind evicted Cache-Bereich,
   resend trägt neue id (epoch > 0), Erstsendung epoch 0 = heutige id-Bytes
   (Byte-Pin wie die Chat-Fixtures).
6. **E2E mute→rotate (loopback, 3 Nodes):** dark sendet 5 Chats, brutals
   Inbound wird ge`mute`t, brutal rotiert, Leg heilt → **alle 5 bei brutal**
   (heute rot: verloren). Dito mit `kill_queue` (heute: hängt nur, grün durch
   Retry — Pin gegen Regression).
7. **E2E Epochen-Discard (loopback):** Nachricht der alten Epoche trifft nach
   Commit ein → Discard → periodischer Resend liefert nach (heute rot).
8. **E2E Reopen/Hard-Kill (loopback):** Sender hart getötet nach Server-Accept
   in gemutete Queue, Reopen → Rewind liefert nach; Empfänger-Fenster
   dedupliziert die Dups (Zustands-Assertion: exactly-once-Wirkung).
9. **E2E Votes/Proposals:** dasselbe Muster mit Proposed/Approved statt Chat —
   ein während der Taubheit abgegebenes Votum erreicht den Sammler, der Block
   sealt (heute rot bei mute+rotate).
10. **Pruning-Gate (storage-unit):** unbestätigter Schwanz hält den Floor,
    bestätigter gibt frei; Karenz-Ablauf verhält sich wie heute.
11. **Backlog > 1000 (unit, mls):** expliziter SenderRatchet-Config-Pin +
    Decrypt nach 5-stelligem Forward-Sprung.

Bestehende Keystones (Chat-Byte-Fixtures, co_equality, Determinismus) bleiben
grün — nichts an Log-/Chain-Formaten ändert sich.

## 6. Etappen (jede endet grün + gepusht auf master)

- **E1 ✅ (82c27e7) — V1-Cooldown-Fix** (net.rs, Test 1).
- **E2 ✅ (5f7198e) — Empfangsfenster + Envelope-Dedup** (molt-core
  AcceptedWindow, TransportState additiv; engine Accept-Punkt; SaveAccepted-
  Merge-Arm in molt-storage).
- **E3 ✅ (6723292) — ACK-Frame** (MESH_ACK_TAG; Konsumption im SUPERVISOR —
  kein neues Command, §4.3 verfeinert; Dup-getriggerte Re-ACKs; Leg-up-ACK).
- **E4 ✅ (636b71e) — Sender-Floor, Build-Rewind, periodischer Resend mit
  Backoff+Give-up-Loudness, msg_id-Epoche (Byte-Pin für Epoche 0),
  Cache-Eviction (Rewind + Min-Floor).**
- **E5 ✅ (0d8fc3e) — E2E-Keystone** (delivery_guarantee.rs Clean-Close;
  Loopback revive_queue + hub()-Seam; Red-Check verifiziert).
- **E6 ✅ (1c5aa73) — Live-Ratchet-Persist (record-gekoppelt) + Hard-Kill-
  E2E-Pin + SenderRatchetConfiguration(5, 100k) + Pruning-Gate auf
  Acked-Floor + V8-Queue-Delete.**
- **E7 ✅ — Review-Runde über den Gesamt-Diff** (2 unabhängige adversariale
  Läufe, 7 Findings gefixt inkl. 3× HIGH — §8), Doku-Closeout (dieses
  Dokument, CLAUDE.md-Transportabschnitt, MEMORY.md).

## 7. Risiken & Grenzfälle (entschieden)

- **Resend-Duplikate bei Fenster-Regression** (§4.7): akzeptiert, klein,
  dokumentiert; Chat/Announce doppelt gedeckt durch Art-Dedup.
- **W=1024 zu klein bei extremem Log-Tempo:** Aging erklärt Unbestätigtes
  unterhalb high−W für bestätigt — bei 3–9-Personen-Republiken und
  Sekunden-Debounce praktisch unerreichbar; Konstante zentral, notfalls
  hochdrehen.
- **Poisoned message** (Roster-Drop, ewig unbestätigt): Attempt-Cap → laut +
  Max-Backoff; endgültig bereinigt durch Horizont oder Membership-Block.
- **Mixed-Version-Mesh:** `ack_seen`-Gate hält Alt-Peers auf heutigem
  Verhalten; ACK-Discard-Warnungen beim Alt-Knoten sind kosmetisch und enden
  mit dessen Update.
- **ACK-Fälschung:** ausgeschlossen — der Frame ist MLS-authentifiziert
  (Credential = Sender), und `NetAckReceived` ist INTERNAL (kein MCP-Zugriff).
  Ein bösartiges Mitglied kann höchstens SEINE EIGENEN Acks lügen (Selbstschaden:
  es verzichtet auf Nachlieferung bzw. erzwingt Resends an sich selbst —
  gedeckelt durch Backoff-Cap).

## 8. E7-Review (2026-07-28): 2 unabhängige adversariale Läufe, Findings + Auflösung

Beide Reviewer bestätigten Kernmechanik, Bit-Mathematik, ACK-Authentisierung,
msg_id-Epochen, Mixed-Version-Pfad und die Writer-Merge-Trennung als korrekt.
Gefixt (alle mit Test):

1. **Recovery-Inkarnation vs. Accept-Fenster (HIGH):** Ein Recovery-Rejoin
   startet den Seq-Raum neu; das alte Fenster der Survivor hätte JEDEN neuen
   Envelope als Duplikat geschluckt und falsch geackt. Fix:
   `reset_peer_accept_window` am authentifizierten One-Shot-Punkt des
   Recovery-Announce. Die Restore-Variante des Findings ist NACHGEPRÜFT
   GESCHLOSSEN (2026-07-28, Branch delivery-followups): ein Backup-Blob darf
   per §3.3-Allowlist NIE ein `transport.state` tragen (import.rs hard-
   reject; gepinnt in `stage_and_commit_round_trip_into_a_fresh_root` —
   „no queue credentials are ever imported"), also öffnet JEDER Produkt-
   Restore ohne Mesh-Creds → offline → Re-Attach nur übers Recovery-Ritual
   → genau dort feuert dieser Reset. Der ursprünglich skizzierte
   next_seq-Fast-Forward hätte zudem den WP4a-Integritätscheck (Key-Table
   first_seq == Positionszählung, open-scan hard-reject) aufweichen müssen —
   verworfen. Rest-Risiko: nur manuelles Verzeichnis-Kopieren am Produkt
   vorbei (kein Produktpfad).
2. **`seq 0`-Panik (HIGH):** u64-Underflow im Fenster (`overflow-checks`
   gilt auch im Release) — ein craftetes Envelope eines Roster-Mitglieds
   tötete den Actor, Redelivery = Crash-Loop. Fix: seq 0 ist nie gültig,
   Reject im `accept`.
3. **Seq-Raum-Verwechslung Floor↔Cursor (HIGH, beide Reviewer):** Der Floor
   lebte im „eigene Events"-Raum, der Outbox-Cursor ist Ganz-Log-Position →
   Dauer-Rewind-Loop + falsches Degraded für stille Zuhörer, und das
   WP4a-Gate klemmte bei Lurker-Nodes wochenalt fest. Fix: der Floor IST
   jetzt Log-Position (`advance_acked_floor` läuft über fremde/Commit-Seqs
   frei hinweg; nur eigene unbestätigte ackbare Events stoppen ihn), und die
   Outbox self-advanct über rein-fremde Spannen ohne ACK (ein gecachter
   Log-Check pro (floor, head)-Spanne).
4. **ACK-Kadenz hing am 30-s-Presence-Tick (MEDIUM):** Die „3 s"-Debounce
   war real 3–33 s und verlor das Rennen gegen den 30-s-Resend-Timer. Fix:
   eigener 1-s-`NetDeliveryTick` (INTERNAL) für ACK-Flush + die debounced
   Persists; der Leg-up-Sofort-ACK wirkt damit wirklich sofort.
5. **ACK-Spam-Amplification (MEDIUM):** Voll-Verarbeitung (Log-Read auf dem
   Writer-Thread + Snapshot-Save) pro Frame. Fix: 500-ms-Drossel pro Peer,
   Persist nur bei tatsächlichem Floor-/ack_seen-Fortschritt.
6. **`merge_mls_async` blockte den Actor (LOW):** `send` auf vollem
   Writer-Queue im `record()`-Hot-Path. Fix: `try_send` + Drop-Warn; der
   Debounce-Stempel rückt nur bei wirklich enqueuetem Merge vor.
7. **Hard-Kill-E2E war Jitter-grün (Test-Robustheit):** Der Persist-Beweis
   hing an RNG-Timing. Fix: deterministisch — nach Ablauf der Debounce
   erzwingt ein dritter Chat den record-gekoppelten Persist NACHWEISLICH vor
   dem Kill; der ACK geht dreifach raus statt auf ein 700-ms-Fenster zu
   hoffen; beide Nachlieferungen („zwei" + „drei") werden asserted.

Bekannte offene Kleinigkeiten (bewusst zurückgestellt, LOW):
- Ein per Membership entferntes Mitglied hinterlässt bis zum Reopen einen
  `ack_seen`-Cursor, der die Min-Floor-Cache-Eviction pinnt (nur RAM).
- Der E2E heilt per `revive_queue` (gleiche Queue); der Rotate-Adopt-Pfad
  mit Resend auf FRISCHE Queues ist nur unit-gepinnt (`rewind_unacked`) —
  ein voller Rotate-E2E ist ein Follow-up.

## 9. G7 — In-Order-Zustellung (Nachtrag aus der Live-Evaluation, 2026-07-28)

Die Live-Validierung zeigte: at-least-once allein reicht nicht — ein per
Resend geheiltes A erschien ~60 s NACH B. Der User-Auftrag dazu: *"Nachrichten
dürfen nicht in der falschen Reihenfolge ankommen! Wenn A nicht an Client3
geschickt werden kann, dann darf auch B nicht geschickt werden solange A nicht
verschickt wurde."* Umsetzung (Branch delivery-followups):

- **`prev_seq`-Kette (additiv):** Jedes selbst-authored Envelope trägt die
  Seq des vorherigen EIGENEN ackbaren Events (`make_env` stempelt; `apply`
  leitet die Kette her — auch beim Replay; `MlsCommit`s sind ausgenommen,
  ein Empfänger könnte sie nie akzeptieren). `0` = Kettenstart/Alt-Writer →
  ungeordnet wie bisher; `skip_serializing_if` hält alle Alt-Bytes
  (Fixtures, Log-Frames, Hashes) identisch. Re-recorded Peer-Events tragen
  keine Kette (sie werden nie gefannt).
- **Empfänger-Hold:** `cmd_net_delivered` parkt ein Envelope, dessen
  `prev_seq` nicht im Accept-Fenster steht — UNMARKIERT: der Sender hält es
  für unbestätigt, Floor stallt darunter, der Resend liefert den fehlenden
  Vorgänger; ein Crash des Empfängers kostet nur den RAM-Park, den die
  Resend-Maschine von selbst wieder füllt. Landet der Vorgänger, drainiert
  der Park in Seq-Reihenfolge durch denselben `deliver_gated`-Pfad.
  Dup-tolerant, vom Recovery-Fenster-Reset mitgeräumt. **Superseded by §10
  (v0.1.1):** only order-sensitive kinds wait, the gap is asked for, the
  900 s valve and the shed-newest cap are gone.
- **Latenz-Flanken:** `out_of_order_tolerance` 5 → 5000 — die im Server
  gespeicherten ORIGINALE des tauben Fensters kommen nach dem Heal mit
  längst überholten Generationen an und wurden alle
  `TooDistantInThePast`-verworfen (Live-Log: „292 < 415"); jetzt decrypten
  sie sofort, der Resend ist nur noch Backstop. `RESEND_AFTER_SECS` 30 → 10
  (die ACK-Latenz ist seit dem 1-s-Tick ≤ ~4 s), damit ein fehlender
  Vorgänger seine Nachfolger nur Sekunden statt eine Minute verdeckt.
- **Pins:** `a_successor_waits_for_its_predecessor_and_lands_in_order`
  (rot-ohne-Hold verifiziert), `make_env_chains_own_ackable_events_and_
  skips_commits`, `the_park_clears_on_reset_and_releases_stale_entries`,
  `prev_seq_is_byte_invisible_at_zero_and_roundtrips_otherwise`,
  `frames_far_behind_the_ratchet_still_decrypt_after_the_heal`.
- **Evidence vs. silence in a claim sheet (2026-08-04):** `apply_group_ack`
  latches `ack_seen` whenever the sheet SPEAKS about us
  (`window_for(me).is_some()`) — the implied floor may be 0. The rule the
  guard exists for is "a sheet that says nothing ABOUT US proves nothing",
  and requiring a non-zero floor on top of it stranded a REJOINER, whose
  honest floor is zero: `group_floor` stayed `None`, so `rewind_group`
  never republished the span its catch-up was parked on. Pinned from both
  sides (`a_fresh_incarnations_sheet_counts_as_evidence_at_floor_zero`,
  `a_sheet_that_is_silent_about_us_still_proves_nothing`).
- **Fresh-incarnation rule (2026-08-04, N4b §3.1a):** a sender this node
  holds NO accepted history with (empty `AcceptedWindow`) delivers its first
  envelope UNORDERED and seeds the window as the ordering baseline; G7 is
  fully in force from there on. A rejoiner or late joiner enters the
  broadcast mid-stream: the stamped predecessors were published at epochs
  its exporter ring can never open, so parking held the recovery catch-up
  hostage to frames that cannot exist for it — the rejoiner verified its
  anchor and then never saw a block again. Pin:
  `a_first_contact_envelope_delivers_without_a_history_to_order_against`.
- **Re-offer only to owed peers that can hear (2026-11-21, broadcast
  outbox).** §4.4's "peer offline → no resend tick", restored on the 445
  channel: a stall round goes out only if some peer still owed an own
  envelope (`ack_seen`, floor below it) is HEARD - an authenticated frame
  decrypted within the engine's silence window (`chain_lag().silent`,
  120 s). It rewinds only to the lowest floor among those peers. The
  engine hands the verdict over `GroupHandle::set_reach` (1 s delivery
  tick, and at once on `peer_seen` of a silent peer); a quiet stall
  resumes on that event. Skipped rounds publish nothing and spend no
  budget, but keep the ladder and count toward the 8-round `send_failed`.
  Exceptions: the first 2 rounds after a runtime start go out regardless
  (old stamps; a quiet live listener proves itself only by acking), and a
  runtime start publishes one claim sheet, so a returning seat is heard
  even when the relay kept nothing. A seat that concluded
  `seat_locked_out` re-offers nothing until it reads a peer's frame, is
  reopened or rejoins. The tail itself stays owed and un-compacted
  exactly as before. Pins: `a_silent_peer_gets_no_re_offers_until_it_is_heard`,
  `a_heard_slow_peer_keeps_its_resends_beside_a_silent_one`,
  `a_locked_out_seat_re_offers_nothing`,
  `crates/molt-engine/tests/nostr_outbox_quiet.rs`.
- **A resend round skips served checkpoint parts (v0.1.4).** A rewound
  round (below `GroupCursor.offered`) does not re-offer an own
  `CheckpointServedPart`: a part goes out again only as a freshly recorded
  part - on a new chain request, or by the anchor re-push for a returner
  that cannot ask (`ANCHOR_REPUSH_SECS` 600, at most `ANCHOR_REPUSH_MAX`
  12, `molt-engine/src/chain/sync.rs`). A commit is still re-offered (a
  laggard needs it); the dark lock frames keep their own rules. A relay's
  open publish breaker counts the publishes it skips and logs them once,
  when it closes (`relay_resumed relay= skipped=`), not one WARN per
  publish. Pins: `group_runtime::tests::{a_resend_round_skips_served_parts_and_a_first_offer_does_not,
  a_rewound_pass_publishes_past_a_served_part_and_moves_the_cursor_over_it}`,
  `relay_runtime::tests::{a_breaker_episode_reports_its_skips_once,
  an_open_breaker_counts_its_skips_and_a_success_takes_the_count}`.

## 10. G7 by need: a frontier per sender, a buffer, the gap asked for (v0.1.1)

Field 2026-11: after a restart one missing predecessor per sender held a
node deaf for the full 900 s valve - every later envelope of that sender
parked behind it, the park filled (512) and shed the newest, which opened
the next gap. The original of a missing envelope often can never arrive
(MLS: a generation spent before the restart or behind the 5 000
out-of-order window of a newest-first replay; relay: paged out, expired,
pruned), and the sender's stall round is on a 10..600 s ladder plus an
hourly budget, unmoved by a hold that changes no window. Worse, the acked
floor only moves forward (`apply_group_ack`, and the mesh's twin): an
accept window that regressed across a hard stop (saved every 5 s, the
ratchet every 10 s) leaves a seq the sender already counts as acked - no
stall round ever re-offers it, §4.7's "resends absorb a lost save" does
not hold for it.

The accept window itself is the second trap: a seq more than 1024 below
`high` reads as accepted (aged out), the sheet reports it so, and the
sender's floor passes it for good. Whatever lets `high` jump past an
unseen owed seq loses it silently.

- **Frontier.** Per sender, `frontier` C: every envelope the sender owes
  at or below C is accepted or proven unfillable. It is persisted with the
  window (`AcceptedWindow.frontier`, and `links` - the `(prev_seq, seq)`
  pairs accepted above it - both receiver-local, stripped from every ack
  sheet; `0` = legacy, read as `high`). **Nothing is accepted above C +
  1024 without a chain link over an accepted prev**: an envelope whose
  `prev_seq` is an accepted seq of that sender passes at any height - its
  `prev_seq` names the sender's previous OWN ackable event, so nothing
  owed hides between prev and seq and C rises straight to it (2026-11-27:
  ~1,700 log entries that never cross the wire sat between two owed
  envelopes of a flooded sender; the second owed one was held by the cap,
  the receiver's sheet froze, the sender's floor stalled and its tail
  re-offered forever). Anything else above C + 1024 - a `prev_seq` of 0,
  or one the window never accepted - is held as before, so no owed seq
  ever ages out unseen and the sender's floor never
  passes one. C rises only on proof: (a) an accepted envelope whose
  `prev_seq` is at or below C (then on through the stored links); (b) the
  sender's listing of its own seqs above C, up to the first listed seq
  that is neither accepted nor held; (c) for a sender that never answers a
  want, or has left 3 of our listing asks unanswered in this hold episode
  and answered nothing for its 60 s refusal window (`GAP_RESEND_REFUSE`);
  named asks never count, a refused one gets no answer. An answering
  sender is filling the gap and its repeats may be resends for other
  askers (2026-11-28): its resend round passed - a second arrival, in this session, of a
  seq above C (MLS opens a consumed frame only once, so a relay re-delivery
  cannot fake it; a frame re-read after a restart is from an earlier
  session and does not count) - then 5 s later C jumps to just below the
  lowest seq that round re-offered (the round starts at the sender's floor
  and goes up; a hole below it is outside it), never past a held or a D7
  refused seq. Seqs passed over by (c), and listed seqs re-published 3
  times that never landed, are the only losses: `inbound_gap_lost
  member= count= first= via=` (WARN).
- **Buffer.** Decrypted envelopes that may not be applied yet are kept,
  unaccepted: anything above C + 1024, and an order-sensitive one behind a
  missing seq. They are applied bottom-up as C rises, so a newest-first
  replay catches up entirely from what the relay sent, without a resend.
  Bounded by 64 MiB across all senders (a card nears the 70 KiB payload
  budget: ~900 of the largest, tens of thousands of chat and votes); past
  it the highest seq of the largest buffer is shed, becomes missing again
  and stays owed. A restart loses the buffer; its frames are spent, the
  window never claimed them, C and the links come back with it, and what
  is still owed is listed or re-offered.
- **Order.** Order-free kinds at or below the cap are applied at once:
  `Proposed`, `Withdrawn` (terminal, parks on its card's id), `Committed`,
  `ChainRequest`, `Checkpoint*`, `MembershipProposed`, `VoteRefused`,
  `MeshAnnounced`, `File*`. Chat (`Chat`, `ChatReacted`, `ChatDeleted`,
  `ChatRead`, `FileRemoved`) and stances (`Approved`, `Declined`) wait while
  a seq of their sender below them is missing or held. For ORDER only that
  wait ends when the seq arrives, is answered `gone` or not listed, was
  `resent` and is absent 5 s later, a round passed it, or after 60 s;
  none of these moves C. A seq left unaccepted by the D7 decline park is
  not re-asked and is settled by nothing but the 60 s: re-publishing it
  changes nothing, and longer would hold that member's chat behind a local
  park.
- **Ask.** `GapWant` (`\x00molt-gapwant-v1`): named seqs (≤ 64, a seq
  missing for 2 s, re-asked every 10 s), or `range (after, upto]` (≤ 1024)
  whenever something is known above C. No NAMED want goes out while a
  stored replay is coming in (`GroupHealth.replaying`) - the relay's
  replay fills those itself; the LISTING ask does go out while a replay
  runs: it re-publishes nothing, and a flood between two owed envelopes
  needs it to move C (2026-11-27: the gated ask left a seat 4 hours
  behind a replay flag). A replay is open
  from its REQ until its final EOSE (all pages and the tail), until it is
  given up as stuck (3 rounds), or until its session dies (a reconnect
  opens it again), and it counts as in until the consumer has read every
  frame queued up to that end; then 2 s. Asking a NAMED want earlier made
  the sender re-publish what the relay was about to deliver: an EOSE
  arrives while the last page is still queued unread. What a finished replay still
  lacks is a real hole - among them the rest of a second that held more
  stored frames than one page (`relay replay skipped one second`). The sender re-publishes named own
  envelopes as fresh frames and answers `GapAnswer` (`\x00molt-gapans-v1`)
  `resent`/`gone`; a range is answered with `listing {after, through,
  own}` (≤ 256 seqs, never past its publish cursor), nothing re-published.
  Bounds per asker: each seq re-published at most once per 60 s, 64 frames
  per 10 s, one listing per 5 s, a queue of 64 named seqs (lowest
  first plus one reserved, §13); 384 re-published frames per minute in all; askers served
  round-robin, each read bounded to the asked span.
- **Visibility.** `inbound_held member= missing_seq= held= frontier=
  since_s=` once per episode (after 2 s); a hold stuck for minutes repeats
  `inbound_held_stuck member= held= frontier= since_s=` (WARN, first at
  120 s, then at most once per 600 s) - one INFO line followed by silence
  hid the 2026-11-27 deadlock for four hours; `inbound_held_cleared member=
  since_s= via= unordered= shed= lost=`; `inbound_gap_skipped` per seq
  settled for order (WARN for the 60 s); `inbound_hold_shed` once per
  episode. `StatusView.inbound_held`: per sender `frontier`, `missing_seq`,
  `missing`, `held`, `bytes`, `since`; a row appears too while accepted
  links hang above the frontier. During a long catch-up the frontier
  rises page by page and `held` drains; a frontier that stands still while
  `held` grows is stuck. The restore
  settle (`recovery_auto_approval.md`) keeps waiting while the
  coordinator's stream has a missing or held seq here.
- **Mixed versions.** An older build drops both tags as unknown control
  frames: as a receiver it keeps its old park and ignores `frontier` and
  `links` (it reads `high` as before; what this build buffered is memory
  and gone, still owed); as a sender it never answers, so its holes close
  by its resend rounds (≤ 600 s, its hourly budget) via (c).

Pins: `net::delivery_tests` (`a_newest_first_replay_past_the_window_loses_nothing`,
`an_older_senders_hole_is_never_acked_and_closes_on_its_round`,
`a_listed_hole_is_resent_and_the_frontier_walks_up`,
`a_shed_envelope_stays_owed_and_is_recovered`,
`a_restart_mid_catch_up_loses_nothing_owed`,
`a_frame_re_read_after_a_restart_is_no_round`,
`a_cut_round_passes_only_what_lies_below_it`,
`a_gap_holds_only_order_sensitive_kinds`,
`a_gap_the_sender_disowns_releases_at_once`,
`an_unanswered_gap_falls_back_far_below_the_old_valve`,
`a_resend_round_passing_the_gap_settles_it`,
`a_flood_behind_a_gap_loses_nothing`,
`an_answering_senders_duplicates_are_no_evidence`,
`a_gap_want_is_ours_only_from_the_roster_for_our_stream`,
`an_envelope_chained_to_an_accepted_prev_passes_the_cap`,
`a_far_envelope_without_an_accepted_prev_stays_held`,
`a_long_hold_warns_again_at_a_bounded_rate` (2026-11-27: the cap's chain
link, its pins and the bounded hold warning),
`a_sender_whose_hold_has_answered_still_self_heals_a_cap_held_tail`,
`an_answering_sender_in_progress_never_lets_a_repeat_jump_the_frontier`,
`an_answer_does_not_age_inside_the_senders_refusal_window`,
`a_refused_named_ask_does_not_age_the_flag`,
`unanswered_asks_do_not_carry_into_the_next_episode`
(2026-11-28: the answer flag ages out),
`net::delivery::tests::a_listing_ask_also_runs_while_a_replay_is_coming_in`),
and the loopback keystone `an_envelope_chained_to_an_accepted_prev_crosses_a_log_flood_without_a_re_offer` in
`crates/molt-engine/tests/delivery_guarantee.rs`,
`group_runtime::tests::a_gap_want_is_answered_with_exactly_the_missing_frames`,
`chain::membership_tests::a_restore_keeps_settling_while_the_coordinators_stream_has_a_gap`,
`crates/molt-engine/tests/nostr_inbound_gap.rs`,
`crates/molt-engine/tests/nostr_long_replay.rs`,
`crates/molt-engine/tests/nostr_slow_replay.rs`.

## 11. A restored seat's new incarnation (v0.1.2)

A restored seat's new device numbers its log from the start (the
materialized genesis is seq 1). A window that still holds the old
incarnation's marks drops the new device's frames as duplicates
(everything 1024 below its old `high` reads as accepted), every duplicate
re-arms the ack, and the sheet's old `high` walks the new device's acked
floor past frames nobody applied. Three sources of truth decide what
happens; none of the new rules reads a wall clock (two older §10 rules
do, below).

**1. The re-key merge resets.** The group runtime decodes in one task and
hands a merged re-key (`NetPeerRekeyed`) to the engine over the same
ordered sink as the frames, and MLS keeps no past epoch (`max_past_epochs
= 0`): every frame of that seat delivered after the merge is the new
leaf's, none delivered before it is. So the merge - and the coordinator's
own commit - empties the window (`AcceptedWindow.proof` `merge`) and the
incarnation's request/claim gates with it. The `Restored` block resets
nothing. A window born by first contact in this build (`current`) is
trusted: every later restore of that seat reaches it as a merge.
- **Disk order.** Every merge - received, or this node's own commit -
  lists the re-keyed seat inside the MLS state; that list, not the
  `NetPeerRekeyed` message, is the source: every delivery beat, every
  ratchet persist and every runtime rebuild drains it and resets each seat
  taken, so a message lost to an aborted inbox loses nothing. No ratchet
  snapshot is taken while the list is non-empty (checked under the lock
  the merge takes) or while a reset is not yet queued; a refused queue
  keeps it dirty and retries every beat. The coordinator resets before it
  records the commit. The writer is FIFO: on disk the pair is both-old or
  both-new; a kill in between merges the re-key again at the reopen.
- **Paths that reach a new epoch without the hook.** A seat joining by
  Welcome (founding, a rejoiner's own bootstrap) holds no window yet. The
  epoch-hold retry calls the hook. An import or a restore from an export
  carries no `transport.state` (no window, no ratchet). The one path left
  is an older build that persisted the merged ratchet and lost the window
  save: that window is legacy (2). The test transport's `NetRuntime` path
  snapshots its ratchet without consulting the re-key list (test
  transport only).
- **The committer persists before it publishes.** No peer sends a seat its
  own commit back, so a committer whose merged epoch missed the disk stays
  an epoch behind for good (every frame `past epoch` or opaque). The
  coordinator therefore logs the commit and the ratchet through the gate
  above as ONE writer step (`append_with_mls_blocking`, synced, acked with
  the write's result; `rekey_persist=unconfirmed` when it failed). The
  outbox reads the log through the same writer, so no read returns the
  commit before its epoch is on disk; the delivery task starts after. A
  kill after that leaves it at most AHEAD of the group: the
  outbox publishes own log entries from its persisted cursor, so the
  logged commit goes out at the reopen, sealed under the exporter of the
  epoch it was made at (the ring is part of the MLS snapshot). The late
  merge resets the bystanders' window for the seat; what they sent at the
  old epoch meanwhile reaches the coordinator by re-send. The `Restored`
  block is applied in the same handler, before the re-key, and rides the
  same outbox ahead of it. The owed Welcome rides the same writer step
  (`append_rekey_blocking`, `TransportState::rekey_welcomes`). A reopen
  re-sends it, commit first, on the group's relays plus the restore
  card's, but only after its first catch-up: n-m peers other than the
  restored seat reported their head since the open, on this seat's
  branch (a block it holds; a report off it may hide a later restore
  sealed there), none is ahead and
  nothing is pending (`release_owed_welcomes`, on the beat). A later
  restore this seat did not sign has a signer among any n-m of them. With
  fewer peers heard it waits; nothing gives up. Level peers answer the
  open's catch-up request with their head report (`persistent_chain.md`
  §7.2), so with them online the wait is seconds, not a beacon round. The record ends when a
  relay took the Welcome - one of the card's dialable relays when the
  card names any (`NetWelcomeDelivered`; after a group relay's OK the
  re-sends go to the card's relays only) - or when a frame from the
  restored seat opens here past the re-key's epoch. Until then the waiting
  device is never answered `link outdated`. It also ends when the
  projection names a third device for the seat (`working_nostr_pk`,
  checked on every block applied, every projection rebuild and every
  beat), when the own commit lost a contest, and when this seat is
  evicted (`docs_archive/transport/rekey_binding_plan.md` stage 1). It is held
  (nothing sent) while the projection is back on the seat's pre-restore
  anchor (`from`: a displaced `Restored` block that re-seals without a
  new re-key) or a restore card for the seat names another device; a
  record without `from` holds instead of ending. A held record does not
  mute the old link's device (it hears `link outdated` again). Displaced
  with its own card gone from the vote too, the restore died: the record
  ends once n-m peers reported their head on this branch since the hold began (a
  catch-up may still bring the card back right after a displacement).
  An older build drops the record on rewrite and only loses the re-send.
  A delivery restart that overtakes a queued delivery report sends one
  duplicate Welcome; the device ignores it (`NotForUs` or already in). The delivery of commit and Welcome starts again on
  the relays this node may dial whenever that set moves, and ends with the
  workspace (`a_rekey_delivery_moves_to_a_relay_allowed_after_its_own_were_withdrawn`).
  That link mints only once the seat was silent for
  the window (120 s): before, the mint answers `seat still active`
  (`restore_gate`); the test sets the window to 0. Founding's `add_members` is written whole at the
  seal (the ritual's first disk write). Pins:
  `a_coordinator_killed_right_after_its_rekey_reopens_at_the_new_epoch`,
  `a_coordinator_killed_before_its_rekey_went_out_welcomes_the_device_at_the_reopen`,
  `an_owed_welcome_ends_only_on_positive_evidence`,
  `an_owed_welcome_ends_when_its_own_commit_loses`,
  `an_owed_welcome_ends_at_the_open_when_the_chain_restored_the_seat_again`,
  `a_reopened_coordinator_owes_nothing_out_before_the_catch_up`,
  `a_restore_known_only_from_a_checkpoint_ends_the_owed_welcome`,
  `an_evicted_coordinator_ends_its_owed_welcomes`,
  `a_displaced_restore_holds_the_owed_welcome_until_it_reseals`,
  `a_reopen_waits_for_n_minus_m_head_reports`,
  `a_restore_card_for_another_device_holds_the_owed_welcome`,
  `a_held_owed_welcome_does_not_mute_the_old_links_device`,
  `a_held_owed_welcome_ends_once_its_card_is_gone_and_the_seat_is_level`,
  `a_frame_from_the_restored_seat_ends_the_owed_welcome`,
  `a_rekey_welcome_reaches_a_relay_only_the_restore_card_names`,
  `a_welcome_only_a_group_relay_took_is_sent_again_to_the_card_relay`,
  `a_rekey_welcome_reaches_a_device_listening_only_on_its_card_relay`,
  `a_reopened_coordinator_welcomes_a_device_listening_only_on_its_card_relay`.
- **v0.1.3 note.** (a) Closed by the owed Welcome above. (b) A seat
  behind the group's key reports `mls_behind` (status, and the health
  line `behind the group's key - restore this seat`) once a peer acked it
  at its current epoch, then live frames stood unreadable past one resend
  round while its own frames went unacked. It clears on the next peer ack
  or once the held frames open (`mls_behind_rises_on_a_missed_commit_and_clears_with_it`,
  `a_peer_ack_clears_mls_behind`). A junk frame with no peer heard is no
  lag (`a_junk_frame_alone_online_is_not_mls_behind`); a quiet seat
  (`a_quiet_seat_with_an_unreadable_frame_is_not_mls_behind`) never
  fires and still shows only as `N new messages unreadable`. (d) A seat
  that decided a contest re-publishes the winning commit once per session
  on its own relays (the winner echo,
  `a_winner_crosses_to_a_seat_only_a_bridging_seat_reaches`), stamped
  with the frame that decided it, or with the time when the contest was
  decided off the inbox (drained on the next idle slice). A copy is a
  no-op wherever the winner merged, an older build handles it like a
  resend, and the contest rule is unchanged. A slot armed before a
  restart has no commit bytes, so a contest it wins is not echoed.
  (c) An own commit that never left races a later one. Coordinator C makes
  K_C at epoch N, persists, dies before any relay took it; the device gets
  a new link from seat S, which makes K_S at N. C reopens and re-offers
  K_C: with the lower digest every seat rewinds onto it (the second
  restore undone, the device locked out again); after two or more commits
  during the outage the others ignore K_C and C stays split. v0.1.1 had
  the same (its log re-offered the commit too). v0.1.3 keeps the re-offer;
  a shelf built for it was reverted (it touched states older builds wrote
  and could not replay a re-key of an earlier day). The digest still
  decides this race (stage 2 of `docs_archive/transport/rekey_binding_plan.md` is
  not built). The owed Welcome adds one case: C re-sends it only after its
  catch-up from n-m peers besides the restored seat, and drops it once the
  projection names the second device; any n-m of them include a signer of
  the second restore. With m=1 no reopen ever releases (the device then
  needs a new link).
- Pins: `mls::tests::the_evicted_leaf_cannot_speak_after_the_rekey` and
  the exporter-ring test (an old-epoch frame is refused after the merge),
  `mls::tests::a_merged_rekey_stays_listed_until_taken`,
  `net::restore_reset_tests` (`the_merge_resets_once_and_the_block_resets_nothing`,
  `a_first_contact_window_is_trusted_at_any_time`,
  `the_committers_ratchet_never_reaches_the_disk_before_its_reset`,
  `a_lost_rekey_report_is_drained_and_the_ratchet_persists_again`,
  `an_own_commit_is_logged_with_its_ratchet_in_one_write`,
  `an_own_commit_without_its_ratchet_is_not_called_durable`).

**2. A legacy window is left alone.** A window an older build wrote
(`proof` absent, `unknown`) is neither reset nor proven stale: nothing
the sender sends can prove it - a listing reveals only the publish
cursor, which every stall round rewinds. It gives a hint instead:
duplicates it drops from one seat at rising seqs are counted while
nothing of that seat was accepted this session; at 32 `dup_streak from=
first_seq= last_seq= count=` WARN, once; the first fresh frame ends it
(`dup_streak_cleared`); `status.seats[].dup_streak` carries the count. A
seat whose frames are accepted is not behind a stale window - or that
window was overtaken by the new device's seqs, which nothing can prove:
the hint is off then and `resync_seat` stays available. Accepting frames
does not promote the window: it stays `unknown`, and a resync of it
forgets the request/claim gates too (3).

**3. The operator resyncs.** `resync_seat { member }` (a seat tool) empties
that seat's window (`proof` `operator`, `accept_window_reset
via=operator`). A `current`/`merge` window is the same incarnation: its
request/claim gates and its newest-seen seq stay. An `unknown` window may
describe another incarnation: they go too. It is the heal for a legacy
window that holds the old device, and the only one once the new device's
seqs passed the old `high`. Refused for the own seat and a non-seat; while
the history is owed a second call answers so.

**A reset window owes the stream from its start.** An empty reset window
is history at seq 0: the frontier starts at 0, a later envelope waits
behind its missing predecessors, and the gap asks fetch them - however
long that takes. `status.inbound_held` shows the seat with `from_start`
(waiting for its history). No new rule drops it on a timer; two §10 rules
from v0.1.1 apply to it as to any hold and DO decide a loss by a fixed
time: a sender's resend round that passed (5 s grace, then the frontier
goes below the round's lowest seq: `inbound_gap_lost via=resend_passed`),
and a listed seq re-published three times without landing, each try
given 5 s (`via=resent_absent`). So a v0.1.0 sender ends the wait with
its next resend round, losing what lies below it; one with no unacked
tail never does. `resync_seat { member, give_up: true }` ends it in any
state: below what is held, else at the highest seq accepted, else the next
frame is the baseline (`inbound_gap_lost via=operator count=`; `count` in
log positions).

**A re-delivered frame acts only if it is the newest known from that
seat.** The highest seq accepted or held from a sender this session -
never a dropped duplicate - is the source of "newest"; before any arrival
it is the stored window's `high`, except for a legacy window (it may
describe another device). A `ChainRequest` (round, serve, divergence
clear, claim, seat head) and a `VoteRefused` (notice) act only for a frame
at that seq; an older one - a gap-filler after a restart included - is
applied to state as history. Since gap 26 (2026-11-27) the governance part
of the serve answers a peer's first request since the server's start or
the peer's return, then only a request whose top `known` sample sits below
the server's head with a claim not served before (`persistent_chain.md`);
a tombstone re-serves to one peer at most once per incarnation or return
(the recovery-announce reset clears the peer's mark, so a rejoiner gets
the verdicts again). A
merge reset starts it anew, an operator
resync of a legacy window too; one of a `current` window keeps it. After
a legacy `resync_seat` the seat's re-fetched history arrives ascending
with nothing seen yet, so its old catch-up requests each act once as they
pass: about one per 5 minutes of that device's history, serving at most
once per 30 s, ending with the first frame at its top - a one-off cost of
the operator action (next release: keep `served_at` on an operator resync
and bind `clear_divergence` there to `peer_on_branch`). A
`Committed` block's divergence mark keeps its rule - excused only by a
newer frame that showed the sender on this branch (`peer_on_branch`) -
which an operator resync keeps too.

**Stances** are ordered per card and member by (stamp, wire seq): the
kept own-log event carries the wire seq in `prev_seq` (it is never
published), so the replay rebuilds the marks; an equal pair is the same
frame. A re-delivered old decline never joins a newer one into a
rejection, an old approval never clears a newer decline. Arrival order
between DIFFERENT members still decides a rejection (a decline tips the
card when it lands) - unchanged.

**The sender side.**
- **Ack-ahead guard** (`apply_group_ack`). A sheet whose `high` for us lies
  beyond our log (the tail read from that seq is empty - only the tail is
  read) proves nothing: once per episode the peer's floor falls to 0 with
  `ack_seen`, `ack_ahead from= window_high= own_high=` WARN, and the stall
  rounds re-offer the log. After 8 such rounds (`RESEND_GIVEUP_ROUNDS`,
  the `send_failed` count) the peer is no longer re-offered to; its tail
  stays owed. Only a sheet BELOW the high that opened the episode ends it
  (the peer reset its window): one at or above it may be that stale
  window, overtaken once this log grew past it - acking from it would mark
  frames the peer never had. Meanwhile that peer's floor stays at 0, which
  holds compaction for it until the F4b ack-progress grace releases it
  (`log_compaction.md`); what the peer lacks is then compacted and a later
  resync cannot bring it back. The honest case: a
  seat that imported an export older than its last run reuses seqs its
  peers hold - known limit; restore the seat with a recovery link instead.
- **Regression rewind.** Every sheet carries its writer's clock in
  milliseconds (`GroupAck.at`, additive; an older build writes none and
  never triggers a rewind). This orders ONE peer's sheets by that peer's
  own clock - not a comparison across clocks. The cursor keeps the `high`
  and the stamp of the sheet that last moved the floor (`ack_high`,
  `ack_at`); a sheet stamped later whose `high` is below that `high` no
  longer holds what was acked: the floor falls to what it proves
  (recomputed from `high - 1025`, the last aged-out seq), never below the
  log (`compacted=` counts dropped positions once), `ack_regressed from=
  reported= floor= compacted=` WARN once per episode. A peer whose clock
  once jumped far ahead pins `ack_at`; its rewinds stay off until real time
  passes it (the safe direction). A rewind publishes nothing itself: the
  rounds stay inside the hourly budget (12 plus one heal round).

**Receiver dedup of re-delivered frames**: chat by `MessageId`;
`ChatReacted` with an `op` as an idempotent set/unset; `ChatDeleted`,
`FileRemoved` terminal; `ChatRead` by id; `Proposed` by id; `Committed` by
height; `FileWanted`/`FileServed`/`FileRequested` soft state; stances as
above. A legacy reaction without `op` toggles; no current build sends one.
A chat message older than the retention that a full replay re-lands is
hidden by the read filter and dropped again by the next compaction.

**What heals what**, the restored seat's build × the build of a seat that
kept its old window:

| restored seat \ old-window seat | v0.1.0 / v0.1.1 | v0.1.2 |
|---|---|---|
| v0.1.0 | nothing; frames above the old `high` pass | `resync_seat`; it answers no want: its next resend round, or `give_up`, ends the wait (what it does not re-offer stays lost) |
| v0.1.1 | nothing; frames above the old `high` pass | `resync_seat`; the history comes by listings and named wants (about 6 frames/s) |
| v0.1.2 | refuses the stale acks, re-offers 8 rounds, then waits; frames above the old `high` pass | `resync_seat`; gap asks plus the sender's rewind on the lower sheet |

A window lost to a v0.1.2 merge cannot occur (1).

**Fixed times left in this path**: the accept-window save (5 s), the ack
debounce (3 s) and the live ratchet persist (10 s) are persistence
cadences; the gap asks (after 2 s, every 10 s) and the 60 s order bound
are §10's (order only); the resend ladder (10..600 s) and its hourly
budget are §4.4's. Two pre-existing §10 rules decide a loss by a fixed
time: the 5 s grace after a passed resend round and the 5 s per listed
re-publication (above). None decides a reset or an episode.

**Development nodes.** `RestoreProof` values and the `stances` shape
changed between untagged commits; decoding is tolerant - an unknown
`proof` reads as `unknown`, a `stances` of another shape as empty - so a
workspace never fails to open over them.

Pins: `net::restore_reset_tests`, `chain::stance_order_tests`,
`mls::tests::a_merged_rekey_stays_listed_until_taken`,
`tests::a_development_builds_window_and_card_still_decode` (molt-core),
`group_runtime::tests::{a_sheet_acking_above_the_own_log_is_refused_and_rewinds_the_peer,
a_frozen_stale_sheet_does_not_end_the_episode_once_the_log_passes_it,
an_ack_ahead_episode_reads_the_tail_only_and_stops_after_the_give_up_rounds,
a_newer_sheet_below_the_floor_rewinds_once_per_episode,
a_late_older_or_unstamped_sheet_does_not_rewind,
a_rewind_below_the_compacted_log_counts_what_is_gone,
a_rewind_reads_the_last_explicit_bit_as_unacked}`,
`group_ack::tests::the_stamp_is_additive_both_ways`,
`crates/molt-engine/tests/nostr_recovery.rs`
(`a_seat_that_kept_its_old_window_hears_the_restored_seat_after_a_resync`,
`a_coordinator_killed_right_after_its_rekey_reopens_at_the_new_epoch`,
`a_coordinator_killed_before_its_rekey_went_out_publishes_it_at_the_reopen`),
`crates/molt-engine/tests/nostr_delivery_guarantee.rs`
(`a_receiver_whose_window_regressed_gets_the_tail_again_and_applies_it_once`).

## 12. A clean close publishes what was recorded (v0.1.3, bounded in v0.1.4)

Field, v0.1.3: not one clean close in two days. The close waited for the
round in flight, which never checked the stop, over a backlog of ~5,800
own envelopes at 60-100 a minute; every forced stop then threw the round's
progress away (the cursor was saved at the round's end only), so the next
start re-published the same backlog. v0.1.4 bounds both.

Measured on v0.1.1 and v0.1.2: five `chat_send` answered `ok`, SIGTERM
under a millisecond later - the other seat held one or two until the
stopped seat's next start. The outbox was parked on its wakeup when the
stop came, and the stop won.

**Rule.** A clean close (`CloseWorkspace`, a workspace switch, founding
or joining another republic while one is open, the service's
SIGTERM/SIGINT - all run `persist_net_crypto_on_close`) closes
the group runtime with `GroupHandle::close`: the engine blocks in it, so
it accepts nothing meanwhile. A round in flight ends after the envelope
it is publishing (the stop is checked before every envelope). Then the
outbox offers the own envelopes that no round ever offered - above
`GroupCursor.offered`, the highest seq ever published, which a rewind
never lowers - at most `CLOSE_FIRST_OFFERS_MAX` (64) of them, each to
every relay ONCE, ending at the first one no relay took. A resend round's
remainder (rewound, below `offered`) is not re-offered at the close; it
and anything past the bound are owed from the saved cursor at the next
start. The cursor is saved before every stop and every
`CURSOR_SAVE_EVERY` (32) envelopes of a round, so a hard kill re-offers
at most that many. The gap answers stop at their next turn. Then the ratchet snapshot is taken, so it covers every frame the
pass sealed. `outbox=closed sent= left= [held_at= error=]`. The pass calls
nothing back into the engine, and every sink call of the outbox gives way
to the stop - a blocked engine answers nothing.

**No clock decides the drain.** What bounds it is the transport's
per-publish bounds (`[transport.nostr] connect_timeout_secs` 60,
`publish_timeout_secs` 30): a relay costs at most a dial plus one OK
round-trip, re-asked on a transient refusal only inside that publish
bound - about connect + 2 x publish (120 s by default) - and the relays
are asked concurrently. Every relay unreachable: the first envelope
fails within that bound and the pass ends. One relay accepting while
another hangs: each envelope waits the accepting relay plus the 2 s
grace until the hung one trips its breaker. After a stop by signal, a
second SIGTERM/SIGINT ends the process at once (`stop=forced`, exit 1, no
durable close); a run that ended otherwise (the window closed, stdio
closed) keeps its close. SIGKILL always ends it. The service unit's
`TimeoutStopSec` (180) lies above the farewells' 15 s plus one attempt.
The close shows no progress meanwhile, and MCP requests wait for it.

**Not drained.** A withdrawal (`withdraw()`, a relay left the dialable
set) closes the channel: the pass publishes nothing. A relay the dial gate
refuses (`Withdrawn`) counts as refused: the pass never waits for consent. A plain drop or
`shutdown()` (eviction, the parked-re-key seam, a context reset) stops
at once as before. A hard kill is unchanged - the at-least-once resend
covers it. A current-thread runtime (unit tests) cannot block in place
and drops the handle instead.

Pins: `group_runtime::tests::{a_close_mid_backlog_returns_after_the_bounded_tail_and_the_restart_republishes_nothing,
the_cursor_on_disk_trails_a_running_round_by_at_most_the_save_interval,
the_close_offers_only_what_was_never_offered, the_close_offers_at_most_its_bound,
a_clean_close_publishes_the_tail_the_outbox_never_read,
a_publish_in_flight_at_the_close_is_finished_and_the_pass_sends_the_rest,
a_plain_shutdown_takes_no_final_pass}`; bounds (they hold without the
pass too): `a_withdrawn_close_publishes_nothing`,
`a_gate_withdrawn_relay_ends_the_close_at_once`,
`an_unanswering_relay_holds_the_close_for_one_attempt_only`;
`crates/molt-engine/tests/nostr_clean_stop.rs`,
`crates/molt-app/tests/service.rs` (`a_second_sigterm_ends_a_waiting_close`).

## 13. A tail read before a restart (v0.1.3)

Field shape (a long history): a seat holds a sender's stream behind a gap
while more than a window (1024) of newer envelopes arrives. Those above
`frontier + 1024` are decrypted and held, never accepted - the ack sheet
reports only accepted seqs, so the sender keeps them owed. A restart loses
the hold; the relay copies no longer open (their MLS generations were
consumed), so nothing above the frontier is visible and the seat asks
nothing, while the sender's hourly budget for blind rounds may be spent.
Result: a seat many envelopes short with every surface green.

**v0.1.3 ships the visibility; the open probe is built and switched off**
(`OPEN_PROBE = false`). With it off, gap handling is v0.1.2's, plus the
visibility and the two fixes below.

- **Visible.** `status.behind` and `net_health` (`behind: <seat>`) name a
  sender this seat is short on: held content or an owed gap older than
  10 s (a declined, parked seq is not owed). A sender whose spent budget
  holds a tail reports it in its own field: `status.resend_held` (the owed
  seats) and `resend_held_since`, and in `net_health` as `resend budget
  spent, owed: <seats>`; a granted round, a settled floor, a tail acked
  while held (v0.1.6: before, this one left the note standing) or a
  runtime rebuild clears it. It is not a send failure and never counts
  toward the locked-out verdict. The log has one line per edge:
  `outbox=resend_held floor= owed=` (WARN) when the hold begins,
  `outbox=resend_held_cleared via=round|heal_round|acked` when it ends;
  before v0.1.6 it warned on every stall tick, every 10 s while the floor
  moved (each move resets the ladder). Pin:
  `group_runtime::tests::a_spent_hold_logs_its_edges_only_and_clears_when_the_tail_is_acked`.
- **A `gone` only for what was read** (H1, in v0.1.2 too: a silent
  permanent loss). A sender answering a named ask reads one window below
  the highest seq named; it answered `gone` for every named seq under that
  read, and the asker settled them and walked its frontier past them. Now
  the sender answers only for seqs inside its read; the asker names only
  seqs inside `(frontier, cap]` and ignores a `gone` outside that span. The
  asker's bound alone protects a new seat against a v0.1.2 sender: every
  seq still missing lies above the frontier and every ask below `frontier +
  1024`, so the union of what is pending at the sender never spans more
  than its read.
- **Ask timestamps** move only when the listing ask was published.

**The probe** (built, tested with the switch forced on by a test seam):
after the first replay of a session, a seat asks every sender it holds
history with for the listing of `(frontier, frontier + 1024]`, page by
page, until a short page or an empty "nothing above" listing (`through ==
after`, which this build sends and reads; a v0.1.1/v0.1.2 receiver drops
it). An unanswered ask is judged when the next is due; a sender known to
answer listings is asked again on 10 s doubling to 600 s; one not known
gets one ask. With the probe on, listed seqs are exempt from the 60 s
order bound (never a parked one) - one settled at the bound before a page
listed it is owed again - and a listing or a full page not yet
followed by a short one shows as behind (a full page arms the probe, also
one answering an ask sent before the probe armed). A want or a listing is never
charged to the hourly budget (its own bound: 64 frames per asker per 10 s,
384 per minute, one listing per asker per 5 s).

Why it is off: (1) the fallback exemption holds a stream without bound
when a listed seq is never delivered - a sender that answered and then
went offline keeps its stream held for as long as it is gone; (2) the
three-tries give-up (`LISTED_TRIES`), unreachable in v0.1.2, becomes
reachable through the exemption and gives seqs up as lost; (3) a parked
seq held its sender's stream (fixed, `|| refused`, kept for its return).

**v0.1.4, before it is switched on:** a bound for the exemption tied to the
sender being heard (a sender silent for the order bound releases the
order, as today); `probe_more` (a full page shows as behind) only for
senders known to send the empty listing; a field run over real relays and
Tor. Also: a sender before v0.1.1 answers no listing; the held frames are
memory-only, so a restart fetches them a second time; a sheet field
carrying the sender's log end (additive) would show the gap without a
probe.

**A named seq above a full queue (v0.1.5).** The sender keeps one queue
of at most 64 named seqs per asker. The asker names, per 1 s tick, up to
64 of its lowest missing seqs not named in the last 10 s, never above
`frontier + 1024`. A seq settled for order is not named again; with the
probe on, a page that lists it makes it owed again. So a long tail
arrives as ascending wants. The queue kept the lowest 64, so while more
than 64 lower seqs were outstanding a higher named one was dropped on
every ask (2026-11-29: one seq asked six times, never served, settled at
the order bound). Rule: the queue keeps the lowest 63 named seqs plus one
reserved slot for the lowest seq of the newest want that those 63 leave
out; a turn serves the reserved seq first, then the lowest. Lowest first
moves the asker's frontier fastest (serving the newest want first cut it
from 58 to 16 seqs at 60 s for 200 missing at 1 s a frame); the reserve
costs it at most one frame per turn. The lowest seq the newest want
leaves out is served the next turn; each later want that leaves one out
takes the slot, and a seq inside a chunk of lower ones waits for them -
it may settle at the order bound, then the resend round brings it. A
reserved seq beyond one window above the turn's lowest is read on its
own, so the lowest keep their read. Budgets
(64 frames per asker per 10 s, 384 per minute, the 60 s per-seq refusal)
and the wire are unchanged. With the probe off, a seq the order bound
settled is not named again but stays owed: the frontier never passes it,
so the ack sheet never claims it; what the sender's queue still holds
serves it, else the resend round from the acked floor - a delay of up to
the round ladder (10..600 s, 12 rounds per hour), not a loss.

Pins: `net::delivery_tests`
(`the_switch_off_keeps_v0_1_2_gap_timing_and_a_parked_seq_never_holds`,
`a_gone_outside_the_asked_window_is_ignored`,
`a_rebuild_drops_the_held_resend_note`,
`a_held_resend_is_its_own_note_and_never_a_lockout`,
`a_lying_or_stale_listing_changes_nothing`,
`a_hole_settled_before_its_page_is_owed_again_when_listed`),
`net::delivery::probe_tests` (`a_named_ask_stays_inside_the_cap`,
`a_full_page_before_the_probe_armed_stays_behind_once_delivered` and the
probe's own), `group_runtime::tests::{a_seq_below_the_read_window_is_never_answered_gone,
a_spent_budget_names_the_peers_owed_the_tail,
a_named_seq_above_a_full_queue_is_served_inside_the_budget,
a_long_tail_moves_the_frontier_as_lowest_first_does,
a_seq_named_above_a_full_queue_is_served_within_bounded_turns,
a_reserved_seq_far_above_the_lowest_is_read_on_its_own}`,
`crates/molt-engine/tests/nostr_settled_gap.rs` (the probe-off settle
path: a settled seq still arrives),
`gap::tests::a_gap_want_is_bounded_and_never_names_seq_zero` (the empty
listing); with the probe forced on: `nostr_inbound_gap.rs`
(`a_restart_that_lost_a_far_ahead_hold_shows_it_is_behind_and_fetches_the_tail`,
`a_lost_probe_ask_is_asked_again`,
`two_seats_probing_one_sender_both_get_the_tail`), `nostr_open_probe.rs`.

## 14. Which seat the tail waits for; the sender keepalive (v0.1.5)

Field 2026-11-29: one seat's floor stood still for ~18 h over 80 re-offer
rounds, and the give-up warning named every member, so the stuck one was
not visible. The outbox now reports each peer's acked floor
(`status.seats[].acked_floor`; absent = never acked, the plain-cursor
peer of §4.8). Blame follows each seat's OWN floor, not the group's: at
every re-offer round a seat that is heard and still owed the tail counts
one more round if its floor stands where it stood at the last round; a
moved floor, silence, a paid-off tail or a lockout start the count over.
After 3 such rounds the seat is marked (`pins_floor`), after 8
(`RESEND_GIVEUP_ROUNDS`) `send_failed` (`not acknowledging deliveries -
still resending`) names it; both clear the moment its floor moves. So a
silent seat holding the group floor for days never gets a healthy seat
blamed for the moments it is owed a fresh message, and a returning seat
working through its backlog is not marked. The `send_ok` that clears the
warning also lifts the unreachable pin `send_failed` set. A seat that
never acked is never named. Pins:
`group_runtime::tests::{a_seat_pins_only_while_its_own_floor_stands_heard_and_owed,
the_give_up_warning_names_only_the_seat_that_pins_the_floor,
a_silent_seat_is_not_blamed_for_the_floor,
a_healthy_seat_is_never_blamed_beside_a_silent_one,
a_returning_seat_with_a_moving_floor_is_not_marked,
seats_that_never_ack_are_never_named}`,
`net::seat_report_tests::{status_shows_each_seats_acked_floor_and_the_seat_that_pins_it,
send_ok_lifts_the_pin_send_failed_set}`.

**Sender keepalive (v0.1.5).** Once `KEEPALIVE_SPAN` (384, 3/8 of the
window) log positions passed since a seat's last own ackable envelope,
the next record appends `ChainRequest { from_height: u64::MAX, known: []
}`, so a receiver on v0.1.1-v0.1.3 (v0.1.0 has no cap) - which holds
anything above `frontier + 1024` even when chained - never sees two of
its envelopes further apart than the window, not even around one lost
keepalive plus the envelope in flight. Per receiving build:

| build | what the keepalive does there |
|---|---|
| v0.1.0, v0.1.1 | accepted, acked, beyond its head with no sample: not served; two INFO lines |
| v0.1.2, v0.1.3 | the same, plus `request_seq` advances and the server-side heal loop for the sender is dropped |
| v0.1.4 | accepted, acked; the gap-26 rule finds no claim and serves the open votes ONCE per sender per session (DEBUG), never again until close or `forget_peer_claim` |
| v0.1.5 | dropped right after the accept point: no serve, no claim, no finality report |

So the only positions it adds to another log are v0.1.4's one serve per
sender and session: keepalives do not cascade, and a seat that is behind
(catching up) may send them too. Two LOW side effects on older builds:
on v0.1.2-v0.1.4 each keepalive drops that seat's heal loop for the
sender, so it never raises "heal stuck" about a v0.1.5 seat; on v0.1.2+
a real request with a lower seq arriving after a keepalive is dropped as
stale (the next retry gets through). A quiet log sends none, a stopped or
locked-out seat none, and the keepalive never sends another from inside
its own record (a guard, not only the raised `last_own_ackable`). The
open records its own catch-up request (`request_catchup_on_open`), so
`last_own_ackable` is set at once even when compaction removed the last
own envelope; a restored device is first contact for its peers. Pins:
`net::keepalive_tests` (the span's margin is a compile-time assertion;
the gap, a quiet log, a stopped seat, three seats bounded and settling
under a worst-case echo,
`a_keepalive_is_accepted_and_inert_at_a_peer_ahead_and_a_level_one`,
`a_keepalive_never_recurses_into_another`, and an older receiver's cap
emulated by the `legacy_cap` seam).

## 15. The reopen tail (v0.1.6, gap 10)

A seat hard-killed in a burst can come back short a TAIL: frames its
persisted ratchet already consumed but its engine never accepted. Nothing
above them arrives, so nothing shows a gap. What exposes it: the reopen
records its own catch-up request, and a live sender answers it with a
report, an own envelope chained on its last one (`prev_seq`); the missing
predecessor is then asked for by name (measured: a pure tail of one frame
in 3.6 s). A reopen mid-burst also has open gaps whose listings name the
tail. Otherwise the sender's beacon (300 s) or its resend round brings it.

A log end on the claim sheet (`GroupAck.end`, a receiver below it asking
for the listing) was built for v0.1.6, measured unnecessary end to end -
every tail here arrived with it switched off - and removed before
release; the sheet's bytes are those of v0.1.5.

**A long tail.** A listed seq the 60 s order bound releases holds nothing
behind it but stays owed and named (`released`); a seq the bound settled
before a page listed it is owed again the same way. The frontier waits
for both; it never passes a seq as lost while its sender still holds it.
A released seq is named on a growing interval (10 s doubling to 600 s,
so an offline sender draws a handful of asks, not one per seat every
10 s) and is exempt from the `LISTED_TRIES` give-up: resends that a slow
relay delivers late do not make it lost. Only the sender's `gone`, or the
resend-round rule for a sender that answers nothing (§10(c)), passes it.
Measured 2026-11-30 on a local relay, two seats sharing one
sender's budget, every frame only by ask: 500 frames each in 131 s; 1,000
each (2,000 frames) in 309 s, no resend round. The rate is the sender's
budget: 64 frames per asker per 10 s, 384 per minute in all.

`behind` stays shown for the whole owed episode, not per gap: from the
first seq above the frontier that is not here (missing, released, held,
or the unaccepted prev of an accepted envelope) until the frontier is
level, once it is 10 s old. Between two pages no listed seq is missing
and the top of the tail, arriving by name, names a fresh predecessor;
gap ages alone cleared `behind` there for 10 s with the tail still owed
(2026-11-30, 2 of 3 runs of the ask-only test). Pin:
`net::delivery::tests::behind_holds_between_pages_while_the_tail_is_owed`.

**The open probe stays off.** A reopened seat records its catch-up
request and every live sender answers it with a report chained on its
last own envelope, which exposes a tail the probe would find; what only
the probe adds is a sender that answers nothing, whose own rounds bring
it anyway. Against that it keeps two of §13's three defects:
listed seqs are exempt from the 60 s order bound (a sender that answered
and went offline holds its stream as long as it is gone), and the exemption
makes `LISTED_TRIES` reachable (a seq resent three times without landing is
given up and the frontier passes it). The v0.1.4 conditions (a bound tied
to the sender being heard, a field run) are not built. The engine suite
with the switch on (2026-11-30): 2,066 passed, 5 failed, every failure a
pin of the switch-off behaviour (`the_switch_off_keeps_v0_1_2_gap_timing...`,
`a_hole_settled_before_its_page_is_owed_again_when_listed`,
`a_full_page_before_the_probe_armed_stays_behind_once_delivered`,
`nostr_settled_gap.rs`); none reaches the two defects, which no test covers.

Pins: `net::delivery::tests::{a_listed_seq_released_by_the_order_bound_is_still_asked,
a_seq_settled_before_its_page_is_asked_when_listed,
a_released_seq_of_an_offline_sender_is_asked_less_often_and_kept,
a_released_seq_resent_into_a_slow_relay_is_never_given_up}`,
`nostr_inbound_gap.rs::two_seats_fetch_a_tail_only_the_ask_brings_with_the_probe_off`
(red without `released`: 115 chats never arrived), and the keystone
`crates/molt-engine/tests/nostr_reopen_tail.rs` (a seat hard-killed in a
2,000-chat burst while reading chat, its last frame spent and never
accepted, holds all of them once; the sender's beacon held, its round
pinned at 600 s and never run; red without §16).

## 16. Own sender generations are reserved before use (v0.1.6)

The live ratchet is persisted debounced (`MLS_PERSIST_SECS`, 10 s). A
hard kill therefore restored a ratchet that had already used the
generations sent after the last persist, and the reopened seat used them
again: every peer dropped those frames as spent (`stale group frame
reason="generation already spent"`) until the seat's generation passed
them. Measured before this section: a seat that read chat (one receipt
per read) during a 2,000-chat burst had every ask dropped for more than
4 min after the reopen.

**Rule.** No own sender generation is used twice, whatever the stop,
within two bounds stated below: a skip is capped at `OWN_SKIP_MAX`, and
the first open after the upgrade from v0.1.5 skips a fixed span.

- **Counter.** OpenMLS 0.8.1 does not expose the own generation
  (`RatchetSecret::generation` and `SecretTree::secret_for_encryption` are
  `pub(crate)`, `tree/sender_ratchet.rs:113,119`, `tree/secret_tree.rs:354`),
  and the ratchet secret is HKDF-chained, so stored state is never edited.
  `MlsMember` counts its own successful encrypts per epoch (`OwnSends`).
  The counter trails the v5 snapshot blob (bincode 1 reads ignore trailing
  bytes, so v0.1.3..v0.1.5 restore it unchanged); a blob without it reads
  as 0, which undercounts by a constant within the epoch - safe, see below.
  A contest rewind swaps the counter with the prior-state snapshot and
  makes the epoch align again: the winning branch may carry sends of an
  earlier session under the same epoch number.
- **Reservation.** `TransportState.own_marks` holds, per epoch (4 kept:
  the sender's current one, then the newest), a mark no own generation at
  or above has been used.
  Before the generation equal to the mark is used, the next block
  (`OWN_RESERVE_BLOCK` = 256) is written through the engine's own synced
  writer message (`ReserveOwn`, not the supervisor's allow-list) and the
  send waits for it; a refused write refuses the send (`MlsError::Reserve`,
  one `own_generation_unreserved` warning per refusal episode). The outbox
  then holds its cursor at that envelope and retries on the held-frame
  timer, the close leaves it owed from the cursor; a claim sheet or control
  frame is dropped silently (the next one supersedes it), and a gap answer
  re-publishes nothing, so its asker asks again.
  The clean close writes the marks in the same step as the snapshot
  (`persist_close_crypto_blocking`): the exact position where this session
  moved up to the epoch's mark, else the higher of the mark and the
  position (a session that sent nothing after a hard kill must not lower
  the killed session's mark). A clean reopen after a session that sent
  skips nothing. The loopback test runtime's close keeps the marks, so its
  clean reopen skips up to one block.
- **Skip.** The first own send of a session in an epoch first moves the
  ratchet up to that epoch's mark by `create_message` with an empty payload
  whose ciphertext is dropped (no API advances it otherwise). It runs under
  the same lock as every encrypt, so no frame leaves below the mark. A
  restored snapshot an epoch behind skips when it merges back into the
  epoch the mark names. A blob of an older build (no counter) with no mark
  for its epoch skips `OWN_LEGACY_SKIP` (4,096) once: more than v0.1.5 sends
  between two ratchet persists. A skip above `OWN_SKIP_MAX` (8,192) is cut
  to it with one `own_generation_skip_capped` warning and the send goes on:
  a mark that far above the restored position is damage, and stalling the
  seat would be worse than the reuse it may leave. Burnt generations do not raise the mark; only real
  sends do, so a crash loop without sends never walks the receivers'
  forward window. Like any send, the skip is refused while a proposal is
  pending (`create_message`, `application.rs:27`); this build stores none
  between commits.
- **Why an undercount is safe.** Within an epoch the counter and the real
  generation move together, so they differ by a constant `d >= 0`. Every
  generation used before the stop is below `mark + d`; after the skip the
  real generation is `mark + d`.
- **Handshake.** Commits go out as PrivateMessage under the handshake
  ratchet (`PURE_CIPHERTEXT_WIRE_FORMAT_POLICY` is the default,
  `group/mls_group/config.rs:421-424`), but an own commit is logged with the
  ratchet that made it in one synced writer step (`append_with_mls_blocking`)
  before the outbox can read it, and the epoch then moves on, so a
  handshake generation is never used twice.

**Receivers.** A skip is at most the sends after the last persist plus
one block, and never above 8,192. Every group since v0.1.3 is configured with an out-of-order
tolerance of 5,000 and a forward distance of 100,000 (`ratchet_window`,
`mls.rs:75` at v0.1.3..v0.1.5): a jump is decrypted at once; the
receiver derives the skipped generations and keeps their key and nonce
(about 30 bytes each) until 5,000 are held (`DecryptionRatchet`,
`tree/sender_ratchet.rs:233-254`). No older build sees anything but the
jump.

**Cost.** A skip is one `create_message` per generation (an Ed25519
signature and an AEAD seal), measured 2026-11-30 over 512 generations:
29 ms in a release build (about 15 ms per block), 287 ms in a debug
build. A reservation is one synced `transport.state` write per 256 own
sends.

**Residuals.** A crash loop with one undelivered send per session raises
the mark a block per restart: about 390 restarts in one epoch reach the
receivers' 100,000 forward limit. `ReserveOwn` rewrites and fsyncs the
whole `transport.state` once per 256 own sends while the MLS lock is
held, so inbound decrypts wait for that write.

Pins: `mls::tests::{a_hard_kill_never_reuses_an_own_generation,
a_close_without_sends_keeps_the_mark_of_a_killed_session,
a_rewind_after_a_reopen_aligns_the_winning_branch_again,
a_legacy_blob_skips_once_past_what_the_older_build_may_have_used,
a_skip_beyond_the_cap_is_capped_and_the_send_goes_on,
the_close_keeps_the_newest_marks_only,
a_clean_close_reopens_without_a_jump, a_refused_reservation_refuses_the_send,
the_own_counter_trails_the_v5_snapshot}`,
`tests::{own_generation_marks_rise_and_the_close_writes_them_exactly,
own_generation_marks_keep_the_newest_epochs}` (molt-storage), and the
keystone `nostr_reopen_tail.rs` with receipts on.

## 17. A frame part of the pool refused for its size (v0.1.6)

The guarantee's "published" stays one accepting relay: a frame a relay
refused for its size while another took it is delivered to every peer
that reads the taker, and the ack floor proves the rest. What a seat that
reads only the refusing relay misses is now visible on the sender: each
relay's learned cap, the partial frames, and a warning on a proposal
larger than a known cap (`relay_pool.md` §5.3). Nothing re-offers such a
frame on another path; a pool that holds only small-cap relays for some
seat stays the operator's call.

## 18. Fresh frames first (v0.1.6)

Field 2026-11-29 (counts only): a seat's acked floor stood ~18 h while its
cursor grew ~2,400 positions, 80 re-offer rounds. Each round rewound the
cursor to the floor and walked the whole tail in log order; a frame
recorded meanwhile went out after it - a whole walk late, and with the
stall clock's deadline already due, the `select!` could start the next
round first (measured: 370 re-offers before one fresh frame).

**Rule.** The cursor pair already holds two cursors: `offered`, which a
rewind never lowers, is the fresh cursor, and `log_seq` is the re-offer
cursor. A pass whose `log_seq` equals `offered` is unchanged (log order).
A rewound pass (`publish_pass`, `group_runtime.rs:1707`) walks the
re-offers `(log_seq, offered]` in log order, and before each own re-offer
publishes up to `FRESH_RUN_MAX` (32) own envelopes above `offered`
(`Fresh::run`), reading what the log gained whenever the wakeup moved;
each raises `offered` (saved every 32 and at the end of a run). A fresh
frame waits for at most the one re-offer in flight, and any stream of
fresh frames leaves the tail at least one re-offer per 33 publishes.

**The bound, for older receivers only.** A fresh envelope goes ahead
only while its seq is at most `FRESH_AHEAD_MAX` (640, 5/8 of the window)
above the lowest acked floor among the peers NOT known to run v0.1.6 or
later (`fresh_bound`; a peer that never acked counts at 0, so fresh-first
stays off while one with an unknown build has never acked - the choice
that cannot hurt it). Further up it goes after the tail in the same pass
(before: after the walk, and often after the next round too). The engine
hands the runtime the seats whose declared build is v0.1.6 or later
(`OutboxReach.fresh_safe`, from `status.seats[].build`, updated as each
declaration arrives; builds are runtime-only, so a seat not heard since
the open counts as unknown). With every seat on v0.1.6 or later,
fresh-first is unconditional.

**Why the distance bound.** Without it a seat missing a long tail lost
chats for good (measured: 15 of a 1,500-chat tail in 3 of 3 runs, 0 in 3
tail-first runs). Its window accepted the order-free `ChainRequest` the
reopen records, once that request lay within `frontier + 1024`; the
fresh chats chained on it then passed the cap, and once the 60 s order
bound released them `high` stood more than 1024 above the hole. The
window reads every seq below `high - 1024` as accepted, so the hole was
dropped as a duplicate when the walk brought it, and the claim sheet
acked it (`window_high` 1520 at an acked floor of 497). A bound on the
walk's position (384 above the next re-offer) cured it only while the
receiver kept pace: under a full test suite's load the same run lost
chats again. The trap is the receiver's and older than this rule: v0.1.6
receivers close it (§20); v0.1.4 and v0.1.5 receivers keep it, and only
the sender can keep them out of it. Such a receiver's frontier is at
least its acked floor as the sender last read it, so a fresh frame at
most 640 above that floor stays below its cap. The slack is honest only
while the stored floor is not ahead of the real frontier: after a hard
kill the receiver's window is restored from its last save (every 5 s,
`ACCEPT_SAVE_SECS`), and the sender keeps the floor it read before. The
384 positions between 640 and the cap absorb a regression of up to 384
log positions; a sender that recorded more than that in the receiver's
last 5 s before the kill can still lift its `high` past a hole until its
first sheet after the reopen lowers the floor (`rewind_regressed`).
When the tail is through, `log_seq` jumps to the fresh mark and the rest
goes in log order. A fresh publish that fails is not reported in the run:
the run stops for this pass, the tail is still walked, and the envelope is
published again after it, where the hold and its report happen as before
(a frame refused for good does not keep the tail from going out). No wire
change, no new field; the trickle's busy flag is up only while fresh
frames go out. A pass that consumed a wakeup and then holds marks it
again, so what it queued is not left to the stall clock. The close (§12)
stops first offers at a refused reservation as it does at a held frame:
a later first offer must not raise `offered` over it, now that `offered`
bounds the gap answers. The jump needs the tail read to its end: a read
that comes back empty (a storage read error reads as an empty list) or
stops below `offered` moves nothing (`outbox=read_empty`) and is retried
on the held-frame timer without a round. A round does
not re-offer what it first offered itself: the outbox keeps the `offered`
mark the round began at (in memory, reset by a granted round and by a
walked pass), and a pass after a held one skips the tail above it. A
spent hold is not ended by a quiet round or a shutdown: with the owed
peers unreachable the tail is still held, and the engine keeps showing it.

**Gap answers are bounded by `offered`** (`gap_loop`, `:871`, was
`log_seq`): a named seq above the rewound cursor but offered before was
neither served nor answered (`servable = s <= cursor`, `:910`) until the
walk reached it, and a listing stopped at the cursor (`:875`). A seq above
`offered` stays the outbox's.

**Design answers.**

1. *Receivers.* A fresh frame above a hole is what a lagging receiver
   already sees between rounds (every frame recorded after the tail was
   missed): order-free kinds apply at once, chat and stances wait for the
   hole (`delivery.rs:811`) and the re-offers behind it fill it in the
   same pass, buffered frames apply bottom-up as the frontier rises. If
   the rest of the walk takes longer than the 60 s order bound
   (`GAP_FALLBACK_SECS`), such a chat is released before older ones - the
   same as between rounds today, so not new. A receiver that has the tail
   applies the fresh frame at once (its `prev_seq` is accepted). Gap asks
   the hole may draw are answered from the walk's range now (3.); counts
   under **Measured**. v0.1.3..v0.1.5 (`git show <tag>:crates/molt-engine/src/net/delivery.rs`)
   all buffer frames above a hole or above `frontier + 1024`
   (`HOLD_BYTES_MAX`, 64 MiB) and apply them as the frontier rises; the
   pre-v0.1.4 cap holds a fresh frame far above the frontier until the
   walk moves it, which happens in the same pass. Their round detection
   (§10 (c): a second arrival above the frontier, then the lowest
   re-offered seq) sees fresh frames as first arrivals and the re-offers
   still ascending from the floor. The keepalive's spacing is a property
   of the log, not of the publish order. Not worse for any of them.
2. *One pass, two existing cursors.* A second persisted cursor would
   duplicate `offered`. `published_through` stays the re-offer walk's;
   the held-frame retry, the per-relay breaker and the size refusal sit in
   `publish_with_backoff`, shared by both through `publish_one`; the
   reservation hold (§16) is the same `held.failed(false)`. The group
   runtime has no `resend_epoch`: every publish is a fresh encryption.
   MLS generations follow publish order, not seq order; a re-offer has
   always taken a generation far above that of later seqs, and the
   receivers' tolerance (5,000 back, 100,000 forward) is per generation.
   Nothing reads generation order as seq order.
3. *Gap bound:* `log_seq.max(offered)` for the named seqs and the listing.
4. *Fairness:* fresh first, at most 32 per re-offer and at most 640
   positions above the lowest acked floor; the tail is never
   starved and a fresh frame waits for at most one re-offer.

**Measured** (local relay, 50 ms per publish; the 1,500-chat rows with
both v0.1.6 seats counted as unknown builds, so the bound applies, and
with §20 on the receiver):

| walk | measure | tail first | fresh first |
|---|---|---|---|
| 120 chats, ~6 s, one chat mid-walk | that chat at the healthy third seat | 2.7-6.5 s (59-131 publishes) | 0.11-0.17 s (12-13 publishes) |
| same | the lagging seat's gap asks | 0..4 | 0..4 |
| 1,500 chats, ~75 s, a chat every 2 s (38) | sender's gap re-publishes | 192 | 192 |
| same | lagging seat's named asks | 14 | 14 |
| same | releases at the order bound (`via=fallback`) | 0 | 0 |
| same | chats applied out of order | 0 | 0 |
| same | lagging seat complete after | 90 s | 76 s |
| same, the bound switched off (receiver rule §20 alone) | lagging seat complete after | - | 76 s, nothing lost (15 lost before §20) |

Answering gap wants inside `(log_seq, offered]` while the walk runs costs
nothing measurable here, so it stays.

*Stances.* An older decline released after a newer approval cannot flip
the outcome: each member's stance on a card carries a `(stamp, wire seq)`
mark, and an older one is dropped (`newer_stance`, `proposals.rs:1569`,
called by the approval arm `net/ingest.rs:519` and `register_decline`
`proposals.rs:1594`); arrival order does not decide.

**Residuals.** The re-offer still walks the whole tail (item (e) of
`docs/03_delivery_hardening.md`); a seat on v0.1.5 or older, or one not
heard since the open, whose floor stands more than 640 positions below
the log end (the 18 h field seat) holds fresh frames behind the walk for
everyone, as before this rule, minus the extra round.

Pins: `group_runtime::tests::{a_fresh_frame_goes_out_before_a_long_owed_tail,
the_tail_moves_under_a_steady_stream_of_fresh_frames,
a_gap_want_above_the_rewound_cursor_is_served,
a_fresh_frame_refused_for_good_leaves_the_tail_walk_and_holds_after_it,
a_held_rewound_pass_keeps_the_wakeup_of_what_it_queued,
a_fresh_frame_never_goes_ahead_a_window_above_the_lowest_floor,
a_far_behind_seat_on_a_safe_build_does_not_hold_fresh_frames_back,
a_build_learned_mid_walk_lets_fresh_frames_go_first,
a_failed_read_is_retried_without_a_round,
a_failed_log_read_does_not_count_a_rewound_round_as_walked,
a_round_does_not_re_offer_what_it_first_offered}`, the keystones
`crates/molt-engine/tests/nostr_fresh_first.rs` and
`nostr_fresh_first_long_walk.rs` (both orders, and fresh-first with the
bound off: red before §20); `net::seat_report_tests::only_a_seat_declared_on_a_safe_build_frees_fresh_frames`.

## 19. A round still being acknowledged is no stall (v0.1.6)

Field 2026-11-30 (counts only): after one restart with ~110 owed frames a
peer's hourly budget (`RESEND_ROUNDS_PER_HOUR`, 12, shared with the file
series, plus one heal round) was spent about two minutes in, and the
spent-budget warning repeated every 10 s with a rising floor.
`observe_floor` returned the ladder to its first step (10 s) on every
floor move, so a seat that acked part of each round drew the next round
10 s later, each re-offering the whole remaining tail.

**Rule.** A granted round re-offers up to its end: the cursor (the
`offered` mark) before it rewound (`StallClock::walked_to`). A floor that
moves but stays below that end is the round still being acknowledged:
progress, not a stall, and no reason for a new round. It keeps the
ladder's step and restarts the wait from the move, but never later than
one extra step after the round began (and never past the ladder's
ceiling): the next round comes at most `min(2 x step, 600 s)` after the
round it follows (`step` = the delay the ladder stands at, at least the
step itself). Only a floor at or past the end (or with no round out)
returns the ladder to its first step, as before.

- *Liveness.* With no move the clock runs as before: a truly stalled
  peer waits exactly today's ladder (10 s doubling to 600 s). With moves,
  rounds still come at most one extra step apart, so a seat creeping up
  one frame at a time (hostile, or catching up through gap answers)
  cannot hold off the rounds another seat with a hole above it needs.
- *Fruitless rounds and blame.* A move of the group floor resets the
  fruitless count (only the log level of the round line); the loud
  `send_failed` (8) and the pinning mark (3) count each seat's own floor
  per round, and since rounds keep coming, a seat whose own floor stands
  while it is heard reaches both.
- *Keepalive, fresh-first, heal round.* The end is a log position: a
  keepalive or a fresh frame below it is part of the walk, one above it
  is acked past the end and resets the ladder as any paid tail does. A
  heal round is a granted round and sets its end the same way.

**Measured** (pure ladder over an hour of virtual seconds, production
ladder and budget, a 110-frame tail):

| peer | before | after |
|---|---|---|
| acks a quarter of each round's remainder 5 s after it | 12 rounds in 120 s, budget spent, 10 spent ticks | 10 rounds in the hour, budget not spent |
| acks a quarter of the tail every 15 s from round 1 (60 s) | 4 rounds, paid at 70 s | 2 rounds, paid at 70 s |
| acks 30 frames 5 s into round 1, then nothing | next round 10 s after round 1 | 25 s after (step 20 s from the move) |
| acks the round at once | 1 round | 1 round |
| lowest seat creeps one frame per 9 s, another stands | a round every 10 s, the budget spent in 2 min | rounds at 10, 50, 130, 290, 610, 1210 s ...; the standing seat marked after 3 |

The quarter-per-round peer needs 14 rounds in either rule; the ladder,
not the budget, now paces them. Re-offering only what is missing is item
(e) of `docs/03_delivery_hardening.md`.

Pins: `group_runtime::tests::{a_peer_acking_a_quarter_of_each_round_does_not_spend_the_hour_in_minutes,
a_slow_steady_acker_costs_one_round_per_walk,
a_peer_that_acks_part_and_stops_still_gets_the_next_round,
a_healthy_peer_pays_the_tail_with_one_round_and_resets_the_ladder,
a_creeping_floor_never_holds_off_the_rounds_for_a_standing_seat,
the_stall_clock_counts_forward_progress_only_and_reports_once}`.

## 20. A hole never reads as accepted (v0.1.6)

The window reads every seq below `high - ACCEPT_WINDOW_BITS` as accepted
(§4.2), and the frontier's cap (§10) was meant to keep `high` within a
window of the first hole. The chain link broke that: an envelope above
the cap passed whenever its `prev_seq` was accepted, even when that prev
itself lay above a hole. An order-free envelope inside the cap above a
hole is accepted; one chained on it beyond the cap passed; order-free
ones chained further passed too, and order-sensitive ones followed once
the 60 s bound settled the hole. `high` then stood more than a window
above the hole: the hole read as accepted, the claim sheet claimed it,
the sender's floor passed it, and its late copy was dropped as a
duplicate. Silent loss, reachable without fresh-first wherever a hole
stays open while its sender records more than a window.

**Rule.** A chain link passes the cap only when its `prev_seq` lies at
or below the frontier and the envelope moves the frontier (an unowed one
does not, D-F3): the frontier then rises to it, so `high <= frontier +
ACCEPT_WINDOW_BITS` holds at every accept (a debug assertion in
`deliver_tracked`). An envelope without a `prev_seq` (measured: a reopened sender's first
own envelope, its catch-up request; see *Why prev 0* below) proves nothing about what lies below
it: once the frontier is tracked it joins the frontier only when the
frontier reaches the seq right below it, or a listing passes it; before,
it lifted the frontier straight over a hole, which was then never asked
again (14 chats lost in the long-walk keystone). Anything else above the cap waits in the hold
(bounded by `HOLD_BYTES_MAX`; what it sheds stays owed and is asked
again) and is applied as the frontier rises. The 2026-11-27 flood case
(the prev accepted at the frontier, a span of foreign positions) still
passes. Every other path that accepts goes through the same check or
below the cap: held envelopes apply only up to the cap (`apply_ready`,
the order-bound release included), a gap answer is an ordinary arrival,
a reset or restored window starts from its persisted frontier. Receiver
only: no wire or sheet change. A v0.1.4 or v0.1.5 receiver keeps the
trap; §18's bound keeps fresh frames from walking it into it.

- *A window already trapped.* One an older build stored over the cap
  (`high` more than a window above its frontier) already claims seqs it
  never held. The check is on each accept (it must not lift `high` over
  the cap), not on the stored window, so such a window is warned once per
  sender (`window_high_over_cap member= high= frontier= remedy=resync_seat`)
  and the stream goes on; `resync_seat` for that sender re-fetches what
  it lost.
- *Why prev 0.* The state dump did not carry the own chain
  (`last_own_ackable` is derived only by `apply`), so a seat reopened
  from a snapshot sent its first own envelope with `prev_seq` 0. The
  dump now carries it (`EngineStateDump.last_own_ackable`, additive; an
  older dump falls back to 0). The receiver keeps its prev-0 rule for
  older senders.
- *A gone sender.* A restore's re-key ends the old incarnation's stream:
  what it left held behind a hole that will never fill is applied in seq
  order before the window is reset (`inbound_hold_flushed member=
  count=`), at the merge and at the mesh recovery announce; before, it
  was dropped with the hold. Stances keep their newest-wins marks; no
  window of that incarnation survives, so nothing is lifted.
- *Latency, accepted.* Own frames above the cap that move no frontier
  (`Lock*`, `BranchChoice*`, `CheckpointServedPart`, unowed on the wire)
  wait behind a hole until the frontier is within a window of them: Strict
  Order Mode runs slower while such a hole is open.

Pins: `net::delivery_tests::{an_order_free_chain_never_lifts_the_window_over_a_hole,
the_window_never_rises_a_window_above_the_frontier_in_any_arrival_order,
a_chain_waiting_behind_a_hole_stays_inside_the_hold_bound,
an_envelope_without_a_prev_never_lifts_the_frontier_over_a_hole,
a_stored_window_already_over_the_cap_is_warned_not_fatal,
a_restore_applies_what_the_old_incarnation_left_held,
an_envelope_chained_to_an_accepted_prev_passes_the_cap,
a_far_envelope_without_an_accepted_prev_stays_held}`, the keystone
`delivery_guarantee.rs::an_envelope_chained_to_an_accepted_prev_crosses_a_log_flood_without_a_re_offer`,
`nostr_fresh_first_long_walk.rs` with the sender's bound off, and
`events::tests::a_restored_dump_keeps_the_own_chain_for_the_next_envelope`.
