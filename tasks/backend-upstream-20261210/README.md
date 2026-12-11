# Relay-Update auf Upstream vom 10.12.2026

Christian hat am 10.12. „schauen wir upstream was sich getan hat und ob wir
unser backend updaten sollten“ gefragt, den Weg „NIP-TL umnummerieren,
Upstream zusammenführen, PR, Migrationsprobe“ mit „ja“ beauftragt und das
Ausrollen nach dem Merge mit „ja“ freigegeben. Agent: claude. Buzz-Threads im
Kanal `buzz`: Vorbereitung
`25c8d009bf948cbb58ae403ba0536b3b89b89d72ef8f947e53f4200e76d939d0`, Rollout
`0ae6ce9f8b80ef1c3c22060a9b8924d0f810a3b3ed7a32143832a25bb8c17cb5`.

- Ausgangsstand live: `ae7f9c0a2` (11.11.), Upstream `95dd9d67d`, Schema 86.
- Endstand live: `c2a2d7993` (PR #22 plus PR #23), Upstream `e2abb74e6` vom
  10.12., Schema 133. Werte und Backups: `docs/DEPLOYMENT.md`, Aktiver Stand.

## PR #22: Upstream bis 10.12.

- `1c8ec299e`: NIP-TL-Kinds auf 9080 bis 9085 und 39080 verschoben. Upstream
  belegt jetzt 9050 (`KIND_SOLO_MEMBER_ROLE`) und 39010
  (`KIND_GOVERNANCE_STATE`). NIP-TL ist dunkel, die Produktion hatte kein
  Event dieser Arten.
- `1a89f8523`: Merge von 477 Upstream-Commits, davon 244 im Backend. Upstream
  hat `desktop/` und `mobile/` entfernt (der Desktop kommt aus
  block/buzz-app); die Fork-Anpassungen dort entfallen mit.
- Konflikte: `kind.rs` (beide relay-only-Kinds behalten), buzz-media
  (`storage/versions_xml.rs` aus Upstream, `read_text` an quick-xml 0.41
  angepasst), `side_effects.rs` (Fork-Helfer `soft_delete_a_tag_coordinate`
  bleibt, jetzt mit `Scope::Community`), `deny.toml`, `Cargo.lock` aus
  Upstream mit den Fork-Ständen quinn-proto 0.11.19 und rustix 1.1.6.
- `75df99b77` (Repo-Agent): Beim Übernehmen des Upstream-Locks war
  `quinn-udp` auf 0.5.14 zurückgefallen (RUSTSEC-2026-0538); wieder 0.5.16.
- 40 neue Migrationen `0087` bis `0126` und sieben mit Zeitstempel. Sie
  entfernen alle Trigger, Funktionen und Fremdschlüssel.
- Tests MacBook: fmt, clippy `-D warnings`, die Lint-Gates, `cargo deny`
  grün; `unit-ci` 7.570 von 7.572 (zwei Audio-Login-Tests mit Zeitgrenze,
  einzeln grün). GitHub-CI grün bis auf den Docker-Image-Push (GHCR
  `permission_denied`, seit PR #18).
- Migrationsprobe auf Studio 2 gegen eine Kopie der Produktion: Schema 86 auf
  133 unter 1 s, Events, Kanäle und Mitglieder gleich. Probestart `ready`,
  Repo-Identität schreibt und liest mit neuer und alter CLI.
- Postgres-Spur: 2.061 von 2.158 grün. 96 Tests brauchen OpenSearch, den wir
  nicht betreiben; `hanging_redis_peer_times_out_before_the_health_listener_binds`
  scheitert auch mit reinem Upstream.
- Merge: Der Repo-Agent hat in fünf Runden inhaltlich ohne Befund
  freigegeben, konnte aber nicht mergen. Das Merge-Werkzeug der Fabrik liest
  den PR-Diff über GitHub, und GitHub verweigert ihn ab 300 Dateien
  (HTTP 406). Christian hat am 11.12. um 08:43 UTC selbst gemergt
  (`fad93c4b9`).

## PR #23: Sicherheitsupdates

Branch `fix/sicherheit-cargo-20261211`, gemergt vom Repo-Agenten
(`c2a2d7993`): Lücken in neun Bibliotheken über `Cargo.lock` geschlossen,
eine Version in `buzz-push-gateway/Cargo.toml` angehoben, Ausnahmen aus
`deny.toml` entfernt. Mit ausgerollt.

## Rollout am 11.12.2026, 20:28 Uhr

Build auf Studio 2 im Arbeitsbaum `~/Github/buzz-backend-release-20261210`
(2 min 30 s), Dump mit Prüfung, alte Binaries gesichert, Relay und
Pair-Relay per Umbenennen getauscht und neu gestartet. Nach 3 s `ready`.
Alle Nachweise in `docs/DEPLOYMENT.md`, Aktiver Stand; die Aussagen des
Ergebnis-Posts hat `judge verify` mit 8 von 8 bestätigt.

## Offen

- Verteilte Agenten-CLI (`~/Github/buzz-custom/target/release/buzz` auf
  MacBook und home-1) steht auf `ae7f9c0a2`. Sie schreibt und liest gegen das
  neue Relay; ein Tausch ist nicht nötig, aber möglich.
- Einspielen eines Dumps ab Schema 133 in einem Durchgang ist nicht erprobt.
- Umverteilung aus `events_p_future` in Monatspartitionen (seit 01.11.).
- Merge-Werkzeug der Fabrik für PRs über 300 Dateien (Diff lokal statt über
  die GitHub-API); betrifft jeden künftigen Upstream-Abgleich.
