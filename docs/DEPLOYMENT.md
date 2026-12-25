# Deployment

Dieses Runbook beschreibt den privaten Buzz-Backend-Betrieb auf Mac Studio 2.

## Build und Runtime

- Checkout: `/Users/cschroeder/Github/buzz`, Branch `customizing/cschroeder`
- Build aus isoliertem Git-Arbeitsbaum mit separatem `CARGO_TARGET_DIR`:
  `BUZZ_SOURCE_SHA=$(git rev-parse HEAD) BUZZ_BUILD_ID=backend-<JJJJMMTT>-studio2 BUZZ_BUILD_URL=https://github.com/cwschroeder/buzz/commit/$(git rev-parse HEAD) cargo build --release --locked -p buzz-relay -p buzz-pair-relay`
- Toolchain: vorher `. ./bin/activate-hermit`, damit Hermit-Rust 1.98.1 baut.
  Das Homebrew-Rust 1.99.1 auf Studio 2 steht sonst vorn im `PATH`.
- Eingebauten Quellcommit und Abhängigkeiten am lokalen Health-Listener
  `http://127.0.0.1:8088/_status` prüfen; Readiness allein belegt diese nicht.
- Dienste: `com.buzz.relay` und `com.buzz.pair-relay`
- Öffentliche URL: `https://macstudio-2.taila89eb3.ts.net`
- Lokale Readiness: `http://127.0.0.1:8088/_readiness`
- PostgreSQL: Container `buzz-pilot-postgres`, Port `127.0.0.1:55432`
- Agenten-CLI: `~/Github/buzz-custom/target/release/buzz` auf MacBook und
  home-1. Diesen Pfad nutzen der Pilot (`PILOT_BUZZ_BIN`), die Fabrik-Dienste
  auf home-1 (`BUZZ_PILOT_BUZZ_BIN` in ihren LaunchAgents) und der
  buzz-comms-Helper (`buzz_bin` in `~/.config/buzz-agent/config.json`); auf
  dem MacBook zeigt `~/.local/bin/buzz` dorthin. Auf home-1 ist
  `~/Github/buzz-custom` kein Git-Checkout, nur ein Ordner mit Binaries.
  Aktualisieren erst, wenn das Relay desselben Stands live ist: auf Studio 2
  `cargo build --release --locked -p buzz-cli` im Arbeitsbaum des Relays, das
  alte Binary daneben sichern, das neue per Umbenennen einsetzen.

Vor jedem Neustart wird ein PostgreSQL-Custom-Format-Dump erzeugt und mit
`pg_restore -l` geprüft. Erst danach dürfen die beiden Relay-Dienste neu
gestartet werden. Konflikte, fehlgeschlagene Tests, Builds oder Backups stoppen
den Lauf; die laufende Produktion bleibt dann unverändert.

WICHTIG: Die Postgres-Lane `cargo test -p buzz-db -- --ignored` zerstört die
unter `DATABASE_URL` benannte Datenbank (siehe LEARNINGS.md 2026-09-18). Sie
gehört ausschließlich gegen eine Wegwerf-Kratzdatenbank, nie gegen `buzz`.

Dump wiederherstellen: Ein `pg_restore` in einem Durchgang verliert alle
Events, weil der Trigger der Community-Schreibsperre beim Restore seine
Hilfsfunktion nicht findet. Deshalb in drei Durchgängen einspielen:
`--section=pre-data`, dann `--section=data --disable-triggers`, dann
`--section=post-data`. `--disable-triggers` braucht einen Superuser; im
Container ist `buzz` der `POSTGRES_USER`. Belegt bei der Migrationsprobe am
01.11.2026.
Dumps ab Schema 133 (seit 11.12.2026) enthalten keine Trigger mehr und
sollten sich in einem Durchgang einspielen lassen; das ist noch nicht erprobt.

Migrationsprobe ohne Nebenwirkungen: `buzz-admin migrate` aus demselben Stand
gegen eine Kopie in einer Wegwerf-Instanz. Für einen Probestart des Relays
gegen die Kopie zusätzlich Wegwerfwerte für `BUZZ_RELAY_PRIVATE_KEY` und
`RELAY_OWNER_PUBKEY`, `BUZZ_GIT_CONFORMANCE_PROBE=false` und eigene Ports
setzen. Vorher prüfen, dass Operator-Listener, Workflows und Push-Leases in der
Kopie leer sind. Auf Studio 2 sind dafür `libpq` und `cargo-nextest` per
Homebrew installiert. Die Postgres-Spur läuft mit `scripts/postgres-test-run.sh`
und `BUZZ_POSTGRES_ADMIN_URL` auf die Wegwerf-Instanz.

Offener Betriebspunkt (01.11.2026, claude): Alle Events liegen in der
Auffang-Partition `events_p_future`, Monatspartitionen gibt es nur bis Juni
2026. Seit upstream #8464 will das Relay die Auffang-Partition weiterschieben
und meldet bei jedem Start `Failed to ensure partitions` mit „advancing it
requires an operator“. Der Start läuft weiter; der Startschritt
`PartitionEnsure` endet als `degraded`, `partition_catalog.serving_safe`
bleibt true. Die Umverteilung in Monatspartitionen ist ein eigener
Operator-Schritt mit Backup.

## Aktiver Stand

Deployment am 25.12.2026 um 09:35 Uhr (agy, Freigabe durch Christian mit
„Option A“). Ausgerollt wurde der bereits gemergte Fork-Stand ohne neue
DB-Migrationen.

- Laufzeit-Code: `4723cc236a1c1d1ff2cbf996e5f78f4feb731bf8` (`cwschroeder/buzz`,
  Branch `customizing/cschroeder`, PRs #25 bis #34: Sicherheitsupdates für
  `ecdsa 0.17.1`, `neteq 1.0.4`, `mesh-llm 0.81.0`,
  `launchdarkly-server-sdk 3.4.1` / `lru 0.18.2`, `sqlx` + `libsqlite3-sys`,
  `vite`, `semver`, `parse5`, `postcss-selector-parser`, `buzz-cli`
  HTTP-499-Retry und Release-Compile-Fix für `buzz-relay`). Enthaltener
  Upstream unverändert `e2abb74e6` (block/buzz vom 10.12.).
- Build-ID `backend-20261225-studio2`, Hermit-Rust `1.98.1` im isolierten
  Worktree `~/Github/buzz-backend-release-20261225`. Schema 133 unverändert
  (`max=20261209192103`, 0 neue Migrationen, 0 fehlgeschlagen).
- Gezielte Unit-Tests vor dem Build (mit `ulimit -n 4096` wegen
  `buzz-pair-relay` `test_global_conn_cap`): `buzz-cli` 795, `buzz-pair-relay`
  51, `buzz-relay --lib config::tests::` 112 (gesamt 958 bestanden,
  0 fehlgeschlagen).
- Relay SHA-256: `a5d047a98fe0363cd0bcbf6c383961600e0b25f957c0100381f93c814fa1a1d8`.
- Pair-Relay SHA-256: `8ca2765351c86df9a2ceb884c08bed6923fe1d2f1ac29f1035275e9badac5394`.
- CLI SHA-256 (`buzz`, auf `studio2` und `studio-home-1` unter
  `~/Github/buzz-custom/target/release/buzz` verteilt):
  `b977cefff7f2983c545bb47c1836796e337a0551cd09af098571c05ee9c03f50`.
- PIDs: Relay `40586`, Pair-Relay `40542`.
- Datenstand: vor Neustart 65.812 Events, 155 Kanäle, 21 Mitglieder; nach
  Neustart 65.813 Events (inkl. Buzz-Startpost), 155 Kanäle, 21 Mitglieder.

Nachweise nach dem Neustart: lokal nach rund 2 s `ready`
(`http://127.0.0.1:8088/_readiness`), `_status` mit Build-ID und Quellcommit
wie oben (`postgres=true`, `redis=true`, `partition_catalog.serving_safe=true`).
Extern über `https://macstudio-2.taila89eb3.ts.net` meldet `/_readiness`
`ready`, NIP-11 liefert `source_sha`
`4723cc236a1c1d1ff2cbf996e5f78f4feb731bf8` bei unveränderter `community_id`
`4de1e03a-3a00-428f-8d3a-96a664cd8324`, `self`
`d948598b0c2192cee01e8f324f7356620ff50bb85d06f5b186d9690c510a6e10` und
`pairing_relay_url` `wss://macstudio-2.taila89eb3.ts.net/pair`.
`buzz-relay-health.sh` grün (`edge-readiness`, `pair-relay-advertised`,
`edge-health`). Nach 15 s 3 aktive WebSocket-Verbindungen; authentifiziertes
Lesen im Kanal `buzz` über `project-buzz open buzz` erfolgreich. Im Log nur der
bekannte `Failed to ensure partitions` für `events_p_future`.

Backup auf Studio 2 unter
`~/Library/Application Support/Buzz Pilot/backups/backend-20261225-4723cc236`:
Dump `buzz-before-update-20261225-093426.dump` (60.603.130 Bytes, SHA-256
`8e0518aaebaba7f495532cfd338a89664bbf1aa929c7ede5ff08ac8133faed78`,
`pg_restore -l` Exit 0 mit 770 Zeilen / 759 TOC-Einträgen, erwartungsgemäß ohne
Trigger, Funktionen und Fremdschlüssel ab Schema 133), alte Binaries
`buzz-relay-c2a2d7993`, `buzz-pair-relay-c2a2d7993` und `buzz-vorher-20261212`
(sowie `buzz.bak-20261225` auf `studio-home-1`), `status-vorher.json`,
`status-nachher.json`, `nip11-vorher.json` und `nip11-nachher.json`.

Rückweg: Einfacher Binary-Tausch ohne Datenverlust, da Schema 133 unverändert
blieb. `buzz-relay-c2a2d7993` und `buzz-pair-relay-c2a2d7993` atomar
zurückspielen und beide LaunchAgents mit `launchctl kickstart -k` neu starten.

Logrotation (seit 11.11.2026, claude): Das Zugriffslog `buzz_relay::access`
schreibt je Verbindung, Anfrage und HTTP-Aufruf eine Zeile;
`/private/tmp/buzz-relay.log` wächst seitdem etwa doppelt so schnell, im
Mittel rund 6 statt 3 MB pro Stunde. `RUST_LOG` bleibt unverändert, damit die
Zugriffszeilen für die Diagnose erhalten bleiben. Stattdessen rotiert der
LaunchAgent `com.buzz.relay-logrotate` stündlich:

- Skript `~/.local/bin/buzz-relay-logrotate`, Quelle und plist liegen unter
  [`tasks/backend-upstream-20261111/`](../tasks/backend-upstream-20261111/).
- Ab 100 MB wird das Log kopiert, gekürzt und als
  `~/Library/Logs/buzz-relay/buzz-relay-<Zeit>.log.gz` aufbewahrt, die
  neuesten 10 Generationen bleiben. Ebenso `/private/tmp/buzz-pair-relay.log`.
- Kein Neustart nötig: launchd hält beide Logs mit `O_APPEND` offen
  (`lsof +fg` zeigt `AP`), der Relay schreibt nach dem Kürzen am neuen Ende
  weiter. Erste Rotation am 11.11. um 19:04 Uhr: 113,7 MB zu 2,3 MB, die
  Nahtstelle ohne Lücke.
- Grenze und Zahl der Generationen lassen sich mit `BUZZ_LOG_ROTATE_MAX_BYTES`
  und `BUZZ_LOG_ROTATE_KEEP` unter `EnvironmentVariables` im plist ändern;
  abschalten mit
  `launchctl bootout gui/$(id -u)/com.buzz.relay-logrotate`.

Standardkanal (seit 11.11.2026, claude): #general
(`81e436aa-9e83-593a-af1e-7d934540f48c`) hat `auto_join=true`, gesetzt mit
der menschlichen Pilot-Identität, die der Relay-Owner ist:
`buzz channels update --channel <id> --auto-join true` (kind:9002). Owner oder
Admin des Relays dürfen das, nur für offene, nicht archivierte Stream-Kanäle.
Weil das Relay mit `BUZZ_REQUIRE_RELAY_MEMBERSHIP=true` läuft, treten nur neu
aufgenommene Mitglieder bei (Einladung einlösen oder kind:9030); bestehende
Mitglieder bleiben unberührt, `buzz-admin add-member` löst keinen Beitritt
aus. Der Owner (`2e392aee`) und `fab8af02` waren nie in #general und wurden
am 11.11. auf Christians Wunsch von Hand aufgenommen (kind:9021 und
kind:9000 durch den Owner); seitdem sind alle Relay-Mitglieder drin.
Zurück mit `--auto-join false`.

Media-Prüfung im Schattenmodus (seit 11.11.2026 19:22 Uhr, claude):
`BUZZ_MEDIA_READ_MODE=shadow` in
`~/Library/Application Support/Buzz Pilot/relay.env` auf Studio 2. Das Relay
prüft jeden Medienabruf und jede Veröffentlichung mit Anhängen gegen die
Kanalmitgliedschaft, sperrt aber nichts (im Code jeder Fehlerpfad `Ok`,
`crates/buzz-relay/src/api/media_access.rs`). Ab jetzt zeichnet es
Upload-Nachweise in `media_uploaders` auf, die `enforce` braucht.

- Beobachten:
  - `buzz_media_read_access_total{mode="shadow",reason=...}` mit `allow`,
    `no_ref`, `not_member`, `lookup_error` und `capacity`;
  - dazu `buzz_media_publication_access_total` auf `127.0.0.1:9202/metrics`.
- Erster Stand nach dem Start: Ein vor dem Umschalten hochgeladenes, nie
  verwendetes Bild zählt als `no_ref`, ein neu hochgeladenes als `allow`;
  beide wurden ausgeliefert.
- Antwortzeit der Abrufe (`time_to_response_ms` im Zugriffslog), vorher im
  Median 18 ms:
  - Anhänge aus Nachrichten: 45 bis 55 ms.
  - Avatare: rund 85 ms.
  - Bilder ohne Referenz: rund 120 ms.
  Alle Abrufe ohne Fehler. Die Prüfung hat 8 Plätze (ein Viertel des
  Schreib-Pools von 50, höchstens 8), das reicht für etwa 90 Avatar-Prüfungen
  pro Sekunde.
- Voraussetzung war der gültige Index `idx_events_media_edit_target` aus
  Migration 0086, an allen 8 Event-Partitionen angehängt.
- Dump vor dem Neustart und die vorherige `relay.env` liegen in
  `backups/media-shadow-20261111` (Dump SHA-256 `9ec0f075aead…`, 805 Zeilen).
- Zurück: die Zeile aus `relay.env` entfernen und `com.buzz.relay` neu
  starten.
- Vor `enforce` laut `docs/operator-private-media.md`:
  - Alle Bearbeitungswerkzeuge müssen die Anhänge erhalten. Der Mobile-Editor,
    der Editor der App-Oberfläche und der MCP von `block/buzz-app` tun es noch
    nicht.
  - Medien, die vor `shadow` hochgeladen und nie veröffentlicht wurden,
    brauchen einen neuen Upload.
  - Jeder Agent braucht eigene Upload-Nachweise für seine Avatare.
  - `no_ref`, `not_member` und `lookup_error` vorher über einige Tage
    auswerten.

## Historischer Stand vom 11.12.2026

Deployment am 11.12.2026 um 20:28 Uhr (claude). Christian hat am 10.12. den
Upstream-Abgleich beauftragt und das Ausrollen nach dem Merge freigegeben; PR #22
hat er am 11.12. selbst gemergt, weil das Merge-Werkzeug der Fabrik den Diff
mit 6.293 Dateien nicht abrufen kann (GitHub HTTP 406 ab 300 Dateien).

- Laufzeit-Code: `c2a2d7993ac0eecc706836facf161f5c387d774c`, Merge von PR #23
  (Sicherheitsupdates in `Cargo.lock`) auf PR #22 (`fad93c4b9`).
  Enthaltener Upstream: `e2abb74e6` (block/buzz vom 10.12.).
- Build-ID `backend-20261211-studio2`, Hermit-Rust 1.98.1. Schema 133
  (Migrationen 86 auf 133 beim Start in 335 ms, keine fehlgeschlagen).
- Relay SHA-256: `2c012402ce182d7b3bb404e7263bd48fae8504d335ce53803384462fc7b638a6`.
- Pair-Relay SHA-256: `f06efd041ff6863324624ae466e504a1866f91c0c416a2fa49d16e3ca29fb0a9`
  (mit ausgetauscht).
- PIDs: Relay `97552`, Pair-Relay `97567`.
- Datenstand vor und nach dem Neustart gleich: 58.573 Events, 152 Kanäle,
  21 Mitglieder.
- Ab diesem Schema gibt es keine Trigger, Funktionen und Fremdschlüssel mehr
  (Upstream-Migrationen ab 0087).
- Einzelheiten, Tests und neue Funktionen:
  [Aufgabenbericht](../tasks/backend-upstream-20261210/README.md).

Nachweise nach dem Neustart: nach 3 s `ready`, öffentlich ebenso; `_status`
mit Build-ID und Quellcommit wie oben. NIP-11 behält alle Felder, neu sind
`source_sha`, `workflow_agent_mentions`, `artifacts.summary` und die
Erweiterungen `buzz-admin-adds`, `buzz-dm-agents`, `buzz-groups`,
`buzz-search-from` und `buzz-solo-member-role`. Vier WebSocket-Clients nach
einer Minute wieder verbunden. `buzz media get` eines Bilds mit der neuen CLI
liefert dieselben Bytes (Hash wie in der URL). Lesen und Schreiben im Kanal
`buzz` über die verteilte CLI. Im Log nur der bekannte
`Failed to ensure partitions`.

Backup auf Studio 2 unter
`~/Library/Application Support/Buzz Pilot/backups/backend-20261211-c2a2d7993`:
Dump vor den Migrationen `buzz-before-update-20261211-202809.dump`
(54.987.179 Bytes, SHA-256
`8d4ec3efda2eb3e673db4efd859a7a56358be02ee3e0f94f7220e02491b0bfe1`,
`pg_restore -l` mit 812 Zeilen), alte Binaries `buzz-relay-ae7f9c0a2` und
`buzz-pair-relay-ae7f9c0a2`, NIP-11 und `_status` davor und danach.

Rückweg nur über den Dump: Die Migrationen ab 0087 sind mit `ae7f9c0a2`
nicht verträglich. Dump einspielen in drei
Durchgängen wie oben (der Dump hat noch Schema 86), alte Binaries per
Umbenennen zurück, beide Dienste neu starten. Schreibvorgänge seit dem Dump
gehen verloren. Gruppen (`buzz-groups`) sind standardmäßig an; ihre Regeln
gehen beim Rückweg verloren, abschaltbar mit `BUZZ_GROUPS_ENABLED=false`.

## Historischer Stand vom 11.11.2026

Zwei Deployments am 11.11.2026, dazu ein dritter Neustart nur für die
Media-Einstellung um 19:22 Uhr (claude, Freigabe durch Christian am 10.11.
„Nach Merge deployen“ und am 11.11. „dann updaten“). Den Merge macht der
Repo-Agent der Fabrik, ausrollen darf er nicht; das übernimmt die interaktive
Session.

- Laufzeit-Code: `ae7f9c0a2d2ba8587367104c31eed2a7e4d3fe5e`, Merge von PR #9.
  Enthaltener Upstream: `95dd9d67d` (block/buzz vom 11.11.).
- Build-ID `backend-20261111-studio2`, Schema 86.
- Relay SHA-256: `05f8a05523af8e980e2cc2870a732df04285593abfffb6680c1f0570fc95aa2c`.
- Pair-Relay SHA-256: `9dc1b281271f8690d14056081a9a421f74bece377cc031f42342fda25b7d9b1e`
  (seit dem ersten Deployment unverändert).
- PIDs: Relay `57311` seit dem Neustart um 19:22 Uhr (davor `41590`),
  Pair-Relay `88961`.
- Datenstand: beim zweiten Deployment 18:24 Uhr 43.778 Events, 137 Kanäle,
  16 Mitglieder, vor und nach dem Neustart gleich; beim Media-Neustart
  19:22 Uhr 43.810 Events, 137 Kanäle, 16 Mitglieder.
- Einzelheiten, Tests und neue Funktionen:
  [Aufgabenbericht](../tasks/backend-upstream-20261111/README.md).

Erstes Deployment, 16:45 Uhr: `04498c17001dc6c0828ba26fbe7a2b6a6f7e017a`
(PR #8, Upstream `44b3c4823` vom 09.11.), Migrationen 69 bis 86 beim Start in
112 ms (Startphase `db_migrate` im Relay-Log). Relay SHA-256
`7a033106dbc84b281f8bba66f60ad1c55542f7b8feaee87e61ce53aee31bb610`, Build-ID
`backend-20261110-studio2`. NIP-11 behält alle bisherigen Felder; neu sind
unter anderem `buzz-unlisted-channels`, `artifacts.sync.*`,
`artifacts.incremental.*` und `websocket_query_extensions`.

Zweites Deployment, 18:24 Uhr: `ae7f9c0a2` (PR #9, 14 weitere
Upstream-Commits vom 10. und 11.11.), ohne Migrationen. Nur das Relay-Binary
getauscht und neu gestartet, nach 3 s `ready`. NIP-11 unverändert gegenüber
dem ersten Deployment.

Nachweise nach beiden Neustarts: öffentliche Readiness `ready`, `_status` mit
Build-ID und Quellcommit wie oben, alle NIP-42-Anmeldungen erfolgreich und die
WebSocket-Verbindungen wieder auf dem Stand davor. Authentifiziertes Lesen im
Kanal `buzz` und `buzz media get` eines Testbilds mit gleichem Hash. Ein
anonymer Media-GET gibt 401, weil Blossom eine Anmeldung verlangt. Im
Log nur der bekannte `Failed to ensure partitions` (siehe offener
Betriebspunkt oben).

Backups auf Studio 2 unter `~/Library/Application Support/Buzz Pilot/backups/`:

- `backend-20261111-schema86`: Dump vor den Migrationen
  `buzz-before-update-20261111-164521.dump`, SHA-256
  `bbc7dcfb0ab3afd500fc12770c60ca35ae484329a4e299a9d5c12dda9bd4ed5d`,
  `pg_restore -l` mit 755 Zeilen; alte Binaries `buzz-relay-f2f76c4fa` und
  `buzz-pair-relay-f2f76c4fa`; NIP-11 und `_status` davor.
- `backend-20261111-ae7f9c0`: Dump `buzz-before-update-20261111-182442.dump`,
  SHA-256 `f8c9108d4894461e1aab841ef1c84c7017b93571866a93e444310fbd38f16b8d`,
  805 Zeilen. Gegenüber dem Dump von 16:45 Uhr kamen 50 Einträge hinzu
  (Tabellen, Indizes und Constraints der Migrationen 69 bis 86), keiner
  fehlt. Binaries `buzz-relay-04498c170` und `buzz-pair-relay-04498c170`.

Rückweg: Auf `04498c170` reicht der Tausch des Relay-Binarys, das Schema ist
gleich. Auf `f2f76c4fa` (Schema 68) nur über den Dump von 16:45 Uhr in drei
Durchgängen, wie beim Stand vom 01.11. beschrieben; Schreibvorgänge seit dem
Dump gehen verloren.

## Historischer Stand vom 01.11.2026

Deployment vom 01.11.2026 (claude, Freigabe durch Christian am selben Tag):

- Laufzeit-Code: `f2f76c4faf5ff1d3a12978b4c8187d798a8e2809`, Merge von PR #2
  mit den Sicherheitsupdates vom 31.10. Enthaltener Upstream: `9e8c9fc04`
  (Abgleich vom 25.10.).
- Anlass: Buzz 1.0 (`block/buzz-app`) blendet Funktionen aus, die das Relay im
  NIP-11 nicht anbietet. Neu angeboten werden `nip-cl` (Kanal-Identität,
  Labels — darunter Solo-Chats über `t=buzz.solo` — und System-Kanäle) und
  `buzz-search-sort`, dazu Personensuche über
  `/profiles/search` und Agenten-Presence (kind 20003). Live-Sync für Artefakte
  (`artifacts.sync`, upstream #8522 vom 30.10.) ist noch nicht enthalten.
- Nur `buzz-relay` und `buzz-pair-relay` installiert (per Umbenennen) und neu
  gestartet. Web-Assets, Desktop und Agenten unverändert.
- Relay SHA-256: `06be8367310ccc7df7e5e2591f835c43f55e8edb8ccb6d407416e6d188faf370`.
- Pair-Relay SHA-256: `db7561b768c18786d552505af95ef557ada6ec4debf39405324284e7ab55ed69`.
- PIDs bei Abschluss: Relay `73829`, Pair-Relay `73847`.
- Migrationen 57 bis 68 beim Start erfolgreich. 39.296 Events vor und nach dem
  Neustart.
- Live-Status: Build-ID `backend-20261101-studio2`, Quellcommit wie oben,
  PostgreSQL und Redis erreichbar, Partitionenkatalog sicher.
- Externe Nachweise: öffentliche Readiness `ready`. NIP-11 mit unverändertem
  `self`, unveränderter `community_id` `4de1e03a-3a00-428f-8d3a-96a664cd8324`
  und gleichen `supported_nips`; `supported_extensions` neu mit `nip-cl` und
  `buzz-search-sort`.
  Authentifizierter Kanal-Lesezugriff, Pair-WebSocket beantwortet eine
  Subscription mit EOSE, wieder 4 aktive WebSocket-Verbindungen wie vor dem
  Neustart.
- Log nach dem Neustart: einmal `ERROR Failed to ensure partitions` (siehe
  offener Betriebspunkt oben), sonst kein ERROR oder Panic.
- Keine GUI-Prüfung, der Bildschirm des MacBooks war gesperrt. Mobile ungeprüft.
- Tests und Probe: [Aufgabenbericht](../tasks/backend-upstream-20261101/README.md).

Backups liegen geschützt auf Studio 2 unter
`~/Library/Application Support/Buzz Pilot/backups/backend-20261101`:

- Dump direkt vor dem Neustart: `buzz-before-update-20261101-174834.dump`,
  SHA-256 `b60ce38f97ec79cdaae3fd252d101746308112a563f41d93c57780b92efeeb58`,
  `pg_restore -l` mit 672 Zeilen.
- Alte Binaries `buzz-relay-9e8bd7d` und `buzz-pair-relay-9e8bd7d` (Hashes wie
  im Stand vom 07.10.) sowie das NIP-11 vor dem Update, `nip11-before.json`.

Rückweg nur über den Dump: Die Migrationen 0058 und 0060 entfernen Spalten,
0063 und 0065 Trigger. Das alte Binary läuft deshalb nicht auf Schema 68, ein
Tausch der Binaries allein reicht nicht. Ablauf: beide Relay-Dienste
(`com.buzz.relay`, `com.buzz.pair-relay`) per `launchctl bootout` stoppen und
deaktivieren, Datenbank `buzz` neu anlegen, Dump in drei Durchgängen einspielen
(siehe oben), alte Binaries zurück, Relay starten. Schreibvorgänge seit dem Dump
gehen verloren.

## Historischer Stand vom 07.10.2026

Deployment vom 07.10.2026:

- Laufzeit-Code: `9e8bd7d5b60a9ce10393df280859a676f1dbbb8e`.
  Spätere Dokumentationscommits erfordern keinen Backend-Neustart.
- Enthaltener Upstream: `bd1ff00e487d473bb60691f023a360d4d89e3079`.
  Seit dem bisherigen Upstream-Anker kamen 163 Commits hinzu, davon 45 mit
  Backend-Bezug. Custom-Reconnect-Schutz und Konfiguration bleiben erhalten.
- Nur `buzz-relay` und `buzz-pair-relay` installiert und neu gestartet.
- Relay SHA-256: `67c1338994b6cb20f727c91260c26dffba95d1f09cc79d68efa2d1a5b15d89c9`.
- Pair-Relay SHA-256: `235e847f9e1dcd08ff75b9d59a1ba2539c88a1840921ca6a5b0030e995d63435`.
- PIDs bei Abschluss: Relay `16334`, Pair-Relay `14769`.
- Migrationen 1 bis 56 erfolgreich. Der Index für Migration 0049 wurde vor
  Aktivierung nebenläufig aufgebaut; Katalogdefinition und Gültigkeit geprüft.
- Live-Status: Build-ID `backend-20261007-studio2`, Quellcommit wie oben,
  PostgreSQL und Redis erreichbar, Partitionenkatalog sicher.
- Externe Nachweise: öffentliche Readiness `ready`, NIP-11 Version 0.2.1,
  authentifizierter Kanal-Lesezugriff und echte Pair-WebSocket-Subscription mit
  EOSE. Der letzte Datencheck fand 29.619 Events. Der geprüfte Logabschnitt
  nach dem letzten Neustart enthält keinen ERROR oder Panic.
- Die Browser-Fenstererkennung schlug fehl. Es liegt externe HTTP- und
  Nostr/WebSocket-Prüfung vor, keine abschließende GUI-Prüfung.
- Testumfang und gezielte Nachprüfungen:
  [Aufgabenbericht](../tasks/backend-upstream-20261007/README.md).
  Tests und Migrationsprobe liefen ausschließlich auf isolierten Instanzen;
  die lokale Produktionskopie wurde danach entfernt.

Backups liegen geschützt auf Studio 2 unter
`~/Library/Application Support/Buzz Pilot/backups/backend-20261007`:

- Vor Aktivierung: `buzz-before-activation.dump`, SHA-256
  `9976140f4180aee1250e663ef059438548d375af55d8d31c5f20616e3cfc3b48`.
- Vor dem Neustart mit eingebautem Quellcommit:
  `buzz-before-stamped-restart.dump`, SHA-256
  `3bcacd1ed722f3d2021904389c2d9016fc01c32558174ef8de6365c032b43e2e`.
- Beide Inhaltsverzeichnisse mit `pg_restore -l` geprüft. Alte Relay-Binaries
  und das bereits funktionierende neue Relay ohne Build-Stempel sind gesichert.
- Rollback-Quellanker: `backup/pre-upstream-20261007` auf `331744b9b`.
  Ein Datenbank-Restore muss neue Schreibvorgänge seit dem Dump berücksichtigen.
  Bei einem reinen Problem des Build-Stempels steht das neue, mit Schema 56
  kompatible Binary `buzz-relay-9e8bd7d-unstamped` bereit.

## Historischer Stand vom 18.09.2026

Deployment vom 18.09.2026:

- Customizing-Commit: `0305a5d54` (Merge Upstream `8953cbfff`), Branch-Tip
  inkl. Doku: `a274a8ccf`
- Enthaltener Upstream: `8953cbfff` (25 Commits, inkl. WebSocket-Recovery-
  Telemetrie, DB-Pool-Instrumentierung, S3-Metrik-Isolation, Push-Lease-Fix)
- `buzz-relay`: SHA-256 `a04680fa6ce6352e695a80d9…` (vollständig beim Deploy)
- `buzz-pair-relay`: SHA-256 `bf597efc1e4a176a4da7fb4d…` (neu gebaut — Inputs
  haben sich diesmal geändert, anders als am 09.09.)
- Migrationen: `1` bis `46`; `0045` (Push-Revocation-Tombstones) und `0046`
  (storage_accounting_snapshots) beim Start automatisch angewendet
  (Generalprobe zuvor gegen Kopie des Produktionsdumps bestanden)
- PIDs: Relay `61033`, Pair-Relay `61036`
- Backup: `buzz-before-deploy-0305a5d-20260918-182422.dump` (geprüft)
- Rollback-Anker: Branch `backup/pre-upstream-20260918` (`4a526d35e`) und
  der Dump; zusätzlich der Vorfall-Dump von 16:56 (siehe unten)
- Altlasten bereinigt: 5 Test-Communities (relay.example, ident-test-*,
  test-*.example) und 28 abhängige Zeilen transaktional entfernt; nur noch
  die Produktiv-Community ist vorhanden. Anker dafür: der 18:24er-Dump.
- Nachweise: lokale und öffentliche Readiness `ready`; NIP-11 antwortet;
  Migrationstand 46; 26.220 Produktiv-Events; authentifizierter Kanal-Zugriff
  geprüft; keine Panics im Relay-Log.

### Vorfall 18.09.2026 (Wiederherstellung)

Die buzz-db-Testsuite lief versehentlich mit `DATABASE_URL` auf die
Produktionsdatenbank und setzte sie zurück („404 no community").
Wiederherstellung durch Einspielen des geprüften Dumps
`buzz-before-0305a5d-20260918-165636.dump` in die neu angelegte Datenbank
`buzz`; Datenstand 16:56 Uhr, Verlustfenster bis ca. 17:15 Uhr. Testdatenbanken
und Generalprobe-Datenbank wurden entfernt; Forensik-Dump der kaputten DB
unter `/tmp/buzz-wrecked-*.dump` auf dem Studio. Rollback-Anker bleibt der
Dump `buzz-before-ff8c0d3-20260909-034951.dump` (SHA-256 `4cf40a59…`) plus
Branch `backup/pre-upstream-20260909` (`8f52a3dcc`).

### Bereitgestellt am 18.09. (nach Vorfall)

Merge `0305a5d54` ist deployed (siehe Historischer Stand vom 18.09.2026). Die buzz-db-Postgres-
Lane lief diesmal sicher gegen eine lokale Wegwerf-Postgres (Docker,
postgres:17-alpine, Port 55440): 255 grün, 4 rot — dieselbe „community write
fenced"-Fehlerklasse, die auf purem origin/main mit 7 Ausfällen identisch
reproduziert (merge-unabhängig, seit 05.09. dokumentiert).
