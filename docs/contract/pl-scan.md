# Vertrag: pl-scan (Scanner-Anbindung)

PaperRust-Erweiterung **ohne upstream-Gegenstück** (paperless-ngx v3.4.2 hat weder eSCL noch einen
SMTP-Empfang). Ziel: Scanner anbinden, ohne dass auf dem Gerät ein NAS-Passwort liegt.
Nutzer-Doku: docs/user/scanner.md (DE), docs/user/en/scanner.md (EN).

| Weg | Module | Ergebnis |
|---|---|---|
| Scannen-Knopf (eSCL/AirScan) | `escl`, `job`, `pdf`, `mdns` | ein PDF → `consume_file`, Besitzer = angemeldeter Nutzer, Quelle `WebUI` |
| Geräte-E-Mail (SMTP, nur Empfang) | `smtp`, `token`, `store`, `net` | je Anhang → `consume_file`, Besitzer = Gerätebesitzer, Quelle `ApiUpload` |

Übergabe an die Pipeline (`intake`): genau wie `POST /api/documents/post_document/`
(crates/pl-server/src/upload.rs): Datei in ein eigenes Verzeichnis `SCRATCH_DIR/tmpXXXXXXXX/`
(Unix `0700`), `ConsumableDocument::new(source, path)`, `DocumentMetadataOverrides { filename,
title, owner_id }`, `pl_consumer::task::enqueue_consume_with_id` über den `TaskQueue`-Dienst
(`trigger_source` `web_ui` bzw. `api_upload`) mit **fester Aufgaben-ID** je Datei: eine wiederholte
Übergabe derselben ID ändert in der Warteschlange nichts (`intake::hand_over`, PR-414/PR-116).
Schlägt die Übergabe fehl, wird die Warteschlange gefragt (`Intake::is_queued` → `TaskQueue::status`):
„sicher nicht eingereiht“ → Datei weg; „unbekannt“ → Datei bleibt. Workflows, Rechte, Benachrichtigungen (`/ws/status/`)
laufen dadurch wie beim Upload. Seit 2026-11-14 gibt es nur noch die PaperRust-Warteschlange; die frühere
Einschränkung „nur mit `PAPERRUST_QUEUE=postgres`“ (`pl_server::worker::NEEDS_PG_QUEUE`) ist entfallen.

## Routen (`/api/x-scan/…`, alle `drf_view`, JSON, DRF-Fehlerformat)

Rechte immer serverseitig über `pl_authz::AuthUser` (Session/Token/Basic wie überall, CSRF bei
Session). „add“ = aktiver Nutzer mit `documents.add_document` (Superuser haben alle Rechte).
„SU“ = aktiver Superuser. Fehlende Anmeldung → 401, fehlendes Recht → 403 `{"detail": …}`.

| id | Methode | Pfad | Recht | Anfrage | Antwort |
|---|---|---|---|---|---|
| `scan.scanners.list` | GET | `/api/x-scan/scanners/` | add | – | 200 `{count, results: [{id, name, model}]}`; für SU zusätzlich `base_url, uuid, created, tls_fingerprint` |
| `scan.scanners.create` | POST | `/api/x-scan/scanners/` | SU | `{url, name?}` | 201 Scanner `{id, name, base_url, uuid, model, created, tls_fingerprint}`. Bei `https` wird das dabei gezeigte Zertifikat an den Scanner gebunden (`tls_fingerprint` = SHA-256 hex, sonst `null`). Liest vorher `ScannerCapabilities`; sonst 400 `{"url": ["No eSCL scanner found at this address (…)."]}`; doppelt → 400 `{"url": ["This scanner is already known."]}` |
| `scan.scanners.update` | PATCH | `/api/x-scan/scanners/{id}/` | SU | `{name?, accept_certificate?}` (`name` Pflicht, wenn `accept_certificate` fehlt) | 200 Scanner; unbekannt 404. `accept_certificate: true`: verbindet einmal zum Gerät und bindet den Scanner an das jetzt gezeigte Zertifikat (nur `https`, sonst 400; Gerät nicht erreichbar → 502) |
| `scan.scanners.delete` | DELETE | `/api/x-scan/scanners/{id}/` | SU | – | 204; unbekannt 404 |
| `scan.scanners.capabilities` | GET | `/api/x-scan/scanners/{id}/capabilities/` | add | – | 200 `{scanner, make_and_model, sources: [{source, color_modes, resolutions, formats, max_width, max_height}], state, adf_state}`; Scanner nicht erreichbar → 502 `{code, detail}` |
| `scan.discover` | GET | `/api/x-scan/discover/` | SU | – | 200 `{count, results: [{name, base_url, model, uuid, tls, known}]}` (≈ 3 s); Fehler → `error: "discovery_failed"` |
| `scan.jobs.create` | POST | `/api/x-scan/jobs/` | add | `{scanner, source?, duplex?, resolution?, color_mode?, title?}` | 201 Auftrag (s. u.); belegt 409 `{code: "busy"}`; nicht unterstützt 400 `{code: "unsupported"}`; Gerät 502 (auch `certificate_changed`/`certificate_unconfirmed`, vor dem Anlegen des Auftrags); gemeinsames Speicherbudget belegt 503 `{code: "server_busy"}` |
| `scan.jobs.retrieve` | GET | `/api/x-scan/jobs/{id}/` | add + eigener Auftrag (SU: alle) | – | 200 Auftrag; fremd/unbekannt 404 `{"code": "job_unknown", "detail": "Scan job unknown. Scan jobs are kept in memory only; the server may have been restarted since the scan started."}` (gleicher Text für fremd und unbekannt) |
| `scan.jobs.cancel` | POST | `/api/x-scan/jobs/{id}/cancel/` | wie retrieve | – | 200 `{cancel_requested, job}`; `cancel_requested: false`, wenn der Auftrag schon zu Ende ist oder gerade an die Pipeline übergeben wird (dann wird das Dokument eingelesen) |
| `scan.devices.list` | GET | `/api/x-scan/devices/` | SU | – | 200 `{count, results: [Gerät], smtp: {enabled, listen, port, tls, require_tls, implicit_tls, allow_plaintext, max_mb, error}}`. Geräte gelöschter Besitzer werden dabei widerrufen (s. Tabellen) |
| `scan.devices.create` | POST | `/api/x-scan/devices/` | SU | `{name, owner, allowed_ips?}` | 201 Gerät + `token` (Klartext, **nur hier**). `owner` muss aktiv sein und `add_document` haben, sonst 400 |
| `scan.devices.revoke` | POST | `/api/x-scan/devices/{id}/revoke/` | SU | – | 200 `{revoked: true}`; unbekannt/schon widerrufen 404 |
| `scan.devices.delete` | DELETE | `/api/x-scan/devices/{id}/` | SU | – | 204; nur widerrufene Geräte, sonst 404 |

Felder:

- `source`: `flatbed` | `adf` | `adf_duplex` (Standard `flatbed`); `duplex: true` macht aus `adf`
  `adf_duplex` (mit `flatbed` → 400). `color_mode`: `color` | `grayscale` | `bw`.
  `resolution`: dpi (50–2400, muss in den Fähigkeiten stehen). Fehlt etwas: Farbe (sonst erster
  Modus), 300 dpi (sonst nächstkleinere), Format JPEG (sonst PDF), Bereich = min(Gerät, A4).
- Auftrag: `{id (uuid), scanner, source, state, pages, error: {code, message} | null, task_id, created}`,
  `state` ∈ `scanning`, `processing`, `done`, `failed`, `cancelled`. Fehlercodes: `unreachable`,
  `busy`, `adf_empty`, `jam`, `cancelled`, `unsupported`, `protocol`, `too_large` (eine Seite > 200 MiB),
  `too_many_pages` (mehr als 500 physische Seiten), `job_too_large` (alle Seiten zusammen über
  `PAPERRUST_SCAN_MAX_JOB_MB`), `server_busy` (gemeinsames Speicherbudget aller laufenden Aufträge
  erschöpft), `certificate_changed` / `certificate_unconfirmed` (https-Scanner zeigt ein anderes
  bzw. noch kein bestätigtes Zertifikat), `pdf`, `intake`.
- Gerät: `{id, name, token_hint, owner_id, owner_username, allowed_ips, created, revoked_at,
  last_used, last_ip, documents_received}` – nie `token_hash`.

Nutzer geben **keine Adressen** an: gescannt wird nur mit gespeicherten Scannern (SSRF-Schutz);
Adressen sieht nur SU.

## eSCL-Ablauf (`escl.rs`, `job.rs`)

Quelle: Mopria eSCL Scan Technical Specification 2.x, Verhalten wie sane-airscan.

1. `GET {base}ScannerStatus` (optional): `pwg:State` ≠ `Idle` → `busy`; beim Einzug
   `scan:AdfState` Jam/Misfeed → `jam`, `ScannerAdfEmpty` → `adf_empty`.
2. `POST {base}ScanJobs` (`text/xml`, `scan:ScanSettings` mit `pwg:InputSource` Platen/Feeder,
   `scan:Duplex`, `scan:ColorMode`, `scan:X/YResolution`, `pwg:DocumentFormat` +
   `scan:DocumentFormatExt`, `pwg:ScanRegions` in `escl:ThreeHundredthsOfInches`).
   `201` + `Location` (relativ oder absolut; muss gleicher Host/Port/Schema sein, sonst `protocol`),
   `503` → `busy`, `409` → `adf_empty` (Einzug) bzw. `busy`.
3. `GET {job}/NextDocument` wiederholt: `200` Seite (≤ 200 MB), `503` → 500 ms warten
   (höchstens 600-mal hintereinander), `404` → fertig. Vorlagenglas: nach der ersten Seite fertig.
   Nach `404` mit Seiten: Status prüfen (AdfJam / Auftrag `Aborted` mit `*Jam*`) → `jam`, die
   Seiten werden verworfen. Ohne Seite: Status → `jam` / `adf_empty` / `protocol`. Andere Codes →
   Status → `jam` / `cancelled` / `protocol`, danach `DELETE {job}`.
4. Abbruch: vor jeder Anfrage geprüft → `DELETE {job}` → `cancelled`. Danach (`job::execute`)
   noch einmal vor dem PDF-Bau und unmittelbar vor der Übergabe an die Pipeline → Seiten/PDF
   verworfen, `cancelled`. Die Übergabe ist der Festlegepunkt: Abbruch und Übergabe entscheiden
   unter derselben Sperre (`ScanJob::cancel`/`commit`), ein danach eintreffender Abbruch wird mit
   `cancel_requested: false` abgelehnt – ein bestätigter Abbruch endet nie mit einem Dokument.
5. Grenzen je Auftrag (`job::Limits`): höchstens 500 Seiten – liefert das Gerät eine 501. Seite,
   `DELETE {job}` und Fehler `too_many_pages` (kein abgeschnittener Stapel; genau 500 Seiten sind in
   Ordnung). Alle Seiten zusammen höchstens `PAPERRUST_SCAN_MAX_JOB_MB` MiB (Standard 1024,
   erlaubt 1–65536, gelesen über `pl_core::config::var` bei jedem Auftragsstart; ungültig →
   Warnung im Log, Standard gilt), weil die Seiten bis zum PDF-Bau im Speicher liegen; eine Seite
   wird höchstens bis zum Rest des Budgets gelesen; Überschreitung → `DELETE {job}`, `job_too_large`.
   Je Scanner ein laufender Auftrag (sonst 409 ohne Gerätezugriff).
   Aufträge leben im Speicher des Prozesses, der sie gestartet hat, eine Stunde nach dem Ende entfernt.
   **Physische Seiten** (PR-340): eine `NextDocument`-Antwort kann ein mehrseitiges PDF sein; gezählt
   werden dessen Seiten (`pdf::physical_pages`, gleicher Leser wie beim PDF-Bau), `pages` im Auftrag
   zeigt physische Seiten. Ein zu langes Einzel-PDF oder eine zu lange gemischte Folge →
   `DELETE {job}`, `too_many_pages`; die Seitenzahl des geschriebenen PDFs wird vor der Übergabe
   noch einmal gegen die Grenze geprüft (sonst Datei weg, `too_many_pages`).
   **Gemeinsames Speicherbudget** (PR-341, `job::MemoryBudget` je `Registry`): jedes empfangene Byte
   wird bis zum fertigen PDF `MEMORY_FACTOR` = 2-fach angerechnet (Seite + Kopie beim PDF-Bau).
   Obergrenze `PAPERRUST_SCAN_MAX_TOTAL_MB` (MiB, 1–1048576; nicht gesetzt = 2 × `…_MAX_JOB_MB`,
   Standard also 2048). Passt eine Seite nicht mehr hinein → `DELETE {job}`, `server_busy`; ein
   neuer Auftrag wird nur angenommen, solange mindestens 64 MiB (bzw. das ganze Budget, wenn es
   kleiner ist) frei sind, sonst 503 `server_busy` ohne Gerätezugriff. Freigabe, sobald das PDF
   geschrieben ist. Die gerade laufende Anfrage ist erst nach dem Empfang angerechnet (Überhang
   höchstens eine Seite je Auftrag, ≤ 200 MiB).
6. Übergabe (PR-414, `job::HandoverPolicy`): 5 Versuche mit derselben Aufgaben-ID, Pausen 2/4/8/16 s;
   der Auftrag bleibt so lange `processing`. Danach: Aufgabe in der Warteschlange → `done`;
   sicher nicht eingereiht → Datei weg, `failed`/`intake`; unbekannt (Warteschlange antwortet
   nicht) → Datei bleibt im Scratch-Verzeichnis (Pfad im Log), `failed`/`intake` mit Hinweis.

PDF (`pdf.rs`): JPEG-Seiten unverändert eingebettet (`DCTDecode`, Farbraum aus dem SOF-Segment,
Seitengröße = Pixel / angeforderte dpi · 72 pt). PDF-Seiten über `pl_pdfops::PdfMerger`, andere
Bildformate über `pl_pdfops::convert::images_to_pdf`. Dateiname `scan-YYYY-MM-DD_HH-MM-SS.pdf`.

HTTP-Client: reqwest, Verbindung 5 s, Anfrage 180 s, keine Weiterleitungen, eigener User-Agent
(`pl_core::brand`).

**https (PR-168, `escl::TlsTrust`, `PinVerifier`):** Drucker haben selbst ausgestellte Zertifikate,
eine CA-Kette beweist hier nichts. Stattdessen ist der Scanner an **sein** Zertifikat gebunden:
beim Eintragen durch einen Administrator (`TlsTrust::Capture`) wird der SHA-256-Fingerabdruck des
gezeigten Zertifikats gespeichert (`paperrust_scanner.tls_fingerprint`); danach
(`TlsTrust::Pinned`) wird nur genau dieses Zertifikat angenommen, die Handshake-Signatur wird
normal geprüft (das Gerät muss den Schlüssel besitzen). Anderes Zertifikat → `certificate_changed`
vor jeder Anfrage (also auch vor `POST ScanJobs`); https-Scanner ohne gespeicherten Fingerabdruck
(vor dieser Änderung eingetragen) → `certificate_unconfirmed`. Bestätigen: `PATCH …/{id}/`
`{"accept_certificate": true}` oder Scanner entfernen und neu eintragen. Hostname/Ablaufdatum
werden nicht geprüft (IP-Adressen, selbst ausgestellt) – die Identität ist der Fingerabdruck.
XML: eigener kleiner Baum (`xml.rs`), lokale Namen ohne Namensraum, DOCTYPE abgelehnt,
Tiefe ≤ 32, ≤ 20 000 Knoten, Antworten ≤ 2 MB.

## mDNS (`mdns.rs`)

Eine Anfrage (PTR `_uscan._tcp.local`, `_uscans._tcp.local`, QU-Bit) an `224.0.0.251:5353` von
einem beliebigen Port („legacy unicast“, RFC 6762 §6.7) – PaperRust belegt 5353 nicht. Nach der
halben Zeit einmal wiederholt. Antworten: PTR → SRV (Ziel, Port) → A (IPv4, sonst Absender-IP) +
TXT (`rs` Pfad, Standard `eSCL`; `ty` Modell; `UUID`). Adresse `http(s)://ip:port/<rs>/`.
Parser mit Grenzen (Kompressionssprünge ≤ 32, ≤ 512 Einträge), robust gegen abgeschnittene Pakete.

## SMTP-Empfang (`smtp.rs`)

Start: `pl_server::worker::start_background` (nur HTTP-Modi, nur mit PgQueue) ruft
`pl_scan::smtp::run_if_enabled`; lauscht nur mit `PAPERRUST_SMTP_INTAKE=on`. Fehlerhafte
Einstellungen → Fehler im Log, kein Start (Server läuft weiter); `devices.list` zeigt `smtp.error`.

Einstellungen (docs/SETTINGS.md §1.3, pl-settings Schema): `PAPERRUST_SMTP_INTAKE` (B, off),
`_LISTEN` (B, `0.0.0.0:2525`), `_MAX_MB` (B, 50), `_ALLOWED_IPS` (B), `_RATE_PER_MINUTE` (B, 30),
`_REQUIRE_TLS` (B, off), `_IMPLICIT_TLS` (B, off), `_TLS_CERT` / `_TLS_KEY` (D, PEM-Pfade),
`_ALLOW_PLAINTEXT` (neu, off; noch nicht im pl-settings-Schema → nur Umgebung).

**TLS-Pflicht an Netzadressen (PR-421):** Lauscht der Empfang nicht nur auf Loopback
(`127.0.0.0/8`, `::1`) und ist `_ALLOW_PLAINTEXT` nicht `on`, dann
* ohne Zertifikat: **kein Start**, Fehler im Log und in `devices.list` (`smtp.error`) – das gilt
  auch für die Standardadresse `0.0.0.0:2525`;
* mit Zertifikat: `require_tls` ist immer an (`_REQUIRE_TLS=off` ändert das nicht) – kein `AUTH`,
  kein `MAIL` vor STARTTLS bzw. ohne direktes TLS.
`_ALLOW_PLAINTEXT=on` ist die ausdrückliche Wahl für Altgeräte im vertrauten LAN (dann gilt
`_REQUIRE_TLS` wie eingestellt). Auf Loopback gilt `_REQUIRE_TLS` wie eingestellt.

Protokoll (RFC 5321/4954/3207):

| Befehl | Verhalten |
|---|---|
| Verbindung | IP nicht in `_ALLOWED_IPS` → `554 5.7.1`; IP gesperrt → `421`; > 16 Verbindungen → `421`. Mit `_IMPLICIT_TLS` zuerst TLS-Handshake |
| `EHLO`/`HELO` | `250-SIZE <max>`, `8BITMIME`, `STARTTLS` (wenn Zertifikat und noch kein TLS), `AUTH PLAIN LOGIN` (nicht vor TLS, wenn `_REQUIRE_TLS`), `ENHANCEDSTATUSCODES` |
| `STARTTLS` | `220` → Handshake; noch gepufferte Klartext-Daten → Verbindung zu (Befehlseinschleusung); danach Zustand zurückgesetzt. Ohne Zertifikat `502` |
| `AUTH PLAIN` / `LOGIN` | Token im Passwort (LOGIN: auch im Benutzernamen) → `235`; sonst `535`. Ohne TLS bei `_REQUIRE_TLS` → `530` |
| `MAIL FROM` | vor EHLO `503`; `SIZE=` über Grenze → `552` |
| `RCPT TO` | angemeldet: jede Adresse `250` (Name für diesen Empfang, **keine Weiterleitung**); sonst nur Adresse mit gültigem Token (`scan-…@…`, `name+scan-…@…`) → `250`, unbekanntes Token → `550` (zählt als Fehlversuch), sonst `550 5.7.1 Relaying denied`. ≤ 20 Empfänger, ein Gerät je Nachricht |
| `DATA` | Vor `354` wird das Gerät mit seinem Token-Hash **erneut** gesucht (PR-117): widerrufen, Besitzer inaktiv oder IP nicht mehr erlaubt → `554 5.7.1 Device token is no longer valid`, die Sitzung verliert ihre Anmeldung; Suche fehlgeschlagen → `451`. Dann Punkt-Entschachtelung; über `_MAX_MB` → bis zum Ende lesen, `552`; Mengengrenze → `451`; kein PDF/JPEG/TIFF-Anhang → `554 5.6.1`; **nicht alle** Anhänge übergeben → `451` (s. u.); sonst `250 2.0.0 OK: n document(s) queued` |
| `RSET`/`NOOP`/`VRFY`/`QUIT` | `250`/`250`/`252`/`221`; Unbekanntes `500`, nach 10 Fehlern `421` |

Grenzen: 5 Fehlanmeldungen (auch unbekannte Token als Empfänger) je IP in 10 min → Sperre bis zum
Ablauf; Zeilen ≤ 4 KiB (Befehle) bzw. 1 MiB (DATA); 120 s je Befehl; 30 min je Sitzung.
Anhänge: `pl_parsers::mail::MailMessage::attachments()` (derselbe MIME-Parser wie für Mail-Regeln),
Typ am Inhalt (`%PDF-`, `FF D8 FF`, `II*\0`/`MM\0*`), Dateiname über Django-`sanitize_file_name` +
pathvalidate, fehlende Endung ergänzt. Log: Geräte-ID/-Name, IP, Aufgaben-ID – nie Token.
Nach Erfolg: `paperrust_scan_device.last_used/last_ip/documents_received`.

**Alles oder `451` (PR-116):** `250` gibt es erst, wenn alle unterstützten Anhänge bei der Pipeline
sind. Ablauf (`smtp::deliver`): erst alle Dateien ablegen (Plattenfehler → nichts eingereiht, `451`),
dann einzeln übergeben; beim ersten Fehler `451`. Was bis dahin geschah, wird je Anhang gemerkt
(Schlüssel: Gerät + SHA-256 des Inhalts; im Speicher, 6 h, höchstens 2000 Einträge): schon
übergebene Anhänge werden bei der Wiederholung übersprungen (zählen in `n` mit); ein Anhang mit
unbekanntem Ausgang behält Datei und Aufgaben-ID, die Wiederholung reicht dieselbe ID ein (kein
zweiter Import). Nach einer vollständig angenommenen Nachricht ist nichts mehr gemerkt – dieselbe
Datei später noch einmal ist eine neue Lieferung. Nach einem Neustart ist die Merkliste leer;
dann greift nur noch die Duplikatprüfung des Consumers.

Adresszähler (PR-442): `Limits::blocked` legt für eine Adresse ohne Fehlversuche nichts an und
entfernt abgelaufene Einträge; gespeichert werden nur Adressen mit Fehlversuchen in den letzten
10 min (wie bisher bei > 10 000 Einträgen ausgedünnt).

## Token (`token.rs`)

`scan-` + 26 Zeichen `[a-z0-9]` aus dem OS-RNG (≈ 134 bit, ohne Modulo-Verzerrung), Vergleich
ohne Groß/Klein (Adressen werden manchmal kleingeschrieben). Gespeichert nur `sha256` (hex) und
ein Hinweis (`scan-ab…`). Gilt nur im SMTP-Empfang (eigene Tabelle, eigene Form; pl-authz kennt
es nicht): kein Lesen, kein Löschen. Widerruf sofort (kein Cache). Gerät wirkt nur, solange der
Besitzer aktiv ist.

## Tabellen (`migrations/0001_paperrust_scan.sql`, `0002_scanner_tls_fingerprint.sql`, expand-only)

`paperrust_scanner (id, name, base_url UNIQUE, uuid, model, created, created_by, tls_fingerprint)`
(`tls_fingerprint varchar(64)` seit `pl_scan.0002_scanner_tls_fingerprint`, PR-168; Rückbau
`ALTER TABLE paperrust_scanner DROP COLUMN IF EXISTS tls_fingerprint;`),
`paperrust_scan_device (id, name, token_hash UNIQUE, token_hint, owner_id, allowed_ips, created,
created_by, revoked_at, last_used, last_ip, documents_received)`. Keine Fremdschlüssel auf
Django-Tabellen. Angelegt beim ersten Zugriff (`store::ensure`, Advisory-Sperre) oder mit
`paperrust manage migrate` (`pl_scan.0001_paperrust_scan`, `pl_scan.0002_scanner_tls_fingerprint`).
**Geräte gelöschter Nutzer** (PR-372/PR-380): ohne Fremdschlüssel bleibt die Zeile nach dem Löschen
des Besitzers stehen. Sie kann nichts mehr einliefern (`find_active` verbindet mit `auth_user`);
`store::list_devices` (und `store::revoke_orphaned_devices`) setzt für solche Zeilen `revoked_at`,
damit sie als widerrufen erscheinen und gelöscht werden können. Kein `ON DELETE CASCADE`
(Grundsatz: keine Fremdschlüssel auf Django-Tabellen).
Rückbau: `DROP TABLE IF EXISTS paperrust_scan_device, paperrust_scanner;`

## Oberfläche (frontend-light)

`tools/scan` (`Scan.svelte`, Recht add): Scanner, Quelle, Duplex, Auflösung, Farbe, Titel,
Fortschritt (Abfrage jede Sekunde), Ergebnis/Fehler. `tools/scanners` (`Scanners.svelte`, SU):
Scanner suchen/eintragen/umbenennen/entfernen, Geräte anlegen (Token einmal angezeigt),
widerrufen, löschen, Zustand des SMTP-Empfangs. Seitenleiste: „Scannen“ (add), „Scanner“ (SU).
Texte: `scan.*`, `scanners.*` in allen 10 Katalogen.

## Docker / Desktop

Docker: `docker/docker-compose.smtp-intake.yml` (Zusatzdatei) setzt `PAPERRUST_SMTP_INTAKE=on` und
gibt 2525 frei; ohne sie kein Port. Desktop: kein eigener Code; der Port ist nur offen, wenn der
Empfang eingeschaltet ist (docs/DESKTOP.md §4).

## Tests

| Test | Inhalt | Läuft |
|---|---|---|
| Unit (`src/**`) | Token, XML, eSCL-Fähigkeiten/Status/ScanSettings, mDNS-Pakete (auch kaputte), JPEG→PDF, gemischte Seiten, IP-Listen, SMTP-Konfiguration/Grenzen/Typerkennung, Übergabe-kwargs | immer |
| `tests/escl_tls.rs` | Test-Scanner hinter TLS (127.0.0.1, Testzertifikat): Fingerabdruck beim Eintragen erfasst, danach nur dieses Zertifikat; anderes Zertifikat → `certificate_changed` vor jeder Anfrage (kein Auftrag am Gerät); https ohne bestätigtes Zertifikat → `certificate_unconfirmed` | immer |
| `tests/escl_flow.rs` (Befunde 2026-11) | mehrseitiges PDF je Antwort zählt gegen die Seitengrenze (einzeln, Folge, genau passend); gemeinsames Speicherbudget (`server_busy`, zweiter Auftrag abgewiesen, Freigabe); Übergabe wiederholt mit einer Aufgaben-ID, Datei bleibt bei unbekanntem Ausgang | immer |
| `tests/escl_flow.rs` | Test-Scanner (`tests/support`): Einzug mehrseitig mit 503-Pausen, beidseitig, Vorlagenglas, Stau, belegt (POST/Status), Einzug leer, Abbruch (DELETE), zweiter Auftrag belegt, fremde Location, unerreichbar; Seitengrenze überschritten → `too_many_pages` + DELETE, genau an der Grenze ok, Byte-Budget → `job_too_large`, Abbruch während der letzten `NextDocument`-Anfrage → `cancelled` ohne Dokument, Abbruch während der Übergabe → abgelehnt, Dokument kommt | immer |
| `tests/smtp_flow.rs` (Befunde 2026-11) | Widerruf beendet angemeldete Sitzung (`554` bei `DATA`, auch für Token-Adresse); Teilfehler → `451`, Wiederholung vervollständigt ohne Doppelimport; verlorene Antwort der Warteschlange → kein zweiter Import; Netzadresse mit Zertifikat lehnt Klartext ab | immer |
| `tests/smtp_flow.rs` | lokaler SMTP-Client: AUTH PLAIN/LOGIN, Token als Empfänger, falsches/widerrufenes Token, kein Relay, zu groß (SIZE und DATA), Nicht-PDF, mehrere Anhänge + Pfad-Tricks, Sperre, Mengengrenze, IP-Listen, STARTTLS + Pflicht, Einschleusung nach STARTTLS, direktes TLS | immer |
| `tests/api_db.rs` | HTTP-API mit echter DB (Wegwerf-Kopie von `paperless_snapshot`): Rechte, Scanner eintragen, Scannen → `consume_file` (Besitzer, Quelle, 4-seitiges PDF), Gerät/Token (nur Hash), SMTP mit `PgDevices`, Widerruf sofort, inaktiver Besitzer | `#[ignore]`, braucht `PAPERRUST_SCAN_TEST_ADMIN_URL` |

## Ende-zu-Ende im laufenden Server (2026-11-13)

Fertiges Binary (`paperrust serve --worker`; damals noch mit `PAPERRUST_DJANGO_URL=off`, `PAPERRUST_QUEUE=postgres`, seit 2026-11-14 überflüssig)
auf einer Wegwerf-DB (`pl_scan_e2e` aus `paperless_snapshot`, danach gelöscht), echter Consumer
mit OCR, `PAPERRUST_SMTP_INTAKE=on` auf 127.0.0.1:2531, Light-UI aus `frontend-light/dist`.
Skripte: `crates/pl-scan/tests/e2e_server/`.

| Schritt | Ergebnis |
|---|---|
| `manage migrate` | `pl_scan.0001_paperrust_scan` eingespielt |
| Start | Log „SMTP intake listening WITHOUT TLS“ (Warnung wie vorgesehen), Light-UI eingehängt |
| Gerät per API (Admin), Besitzer alice | 201, Token nur in der Antwort |
| SMTP-Client (Node, AUTH PLAIN, PDF-Anhang 3 Seiten) | `250 … 1 document(s) queued` → Dokument 205, Besitzer alice, 3 Seiten, Aufgabe `api_upload` erfolgreich; Gerät zeigt „zuletzt benutzt“ und 1 Dokument |
| Light-UI als admin: Scanner per Adresse eintragen | Name/Modell übernommen, Liste aktualisiert |
| Light-UI „Scannen“: Einzug, beidseitig, 200 dpi, Graustufen, Titel | Test-Scanner bekam `Feeder`/`Duplex true`/`Grayscale8`/200; 4 Seiten → Dokument 206 „UI-Scan Duplex“, Besitzer admin |
| API als alice (nur Rechte der Gruppe editors): Vorlagenglas | Dokument 207, Besitzer alice, 1 Seite; bob sieht den Auftrag nicht (404), carol 403, alice darf keine Geräte (403) |
| Widerruf im laufenden Server | nächstes AUTH → `535` |

Gefundene Fehler: keine. Kleinigkeit: Die Besitzer-Auswahl beim Gerät zeigt alle aktiven Nutzer;
wer keine Dokumente hinzufügen darf, wird erst beim Speichern abgelehnt (400 mit Meldung).

## Known differences / Grenzen

- **Kein upstream-Gegenstück** – alles PaperRust-Erweiterung (`x-scan`-Präfix wie `x-ai`).
- **Nicht am echten Gerät geprüft** (der laufende Server ist geprüft, s. o.): HP OfficeJet Pro 9010 (eSCL-Antworten, Duplex-Reihenfolge,
  Stau-Meldung, SMTP-Verhalten, ob „SSL“ STARTTLS oder direktes TLS ist). Die Test-Fähigkeiten
  (`tests/data/caps_officejet.xml`) sind nachgebaut, nicht mitgeschnitten.
- Duplex-Seiten werden in Lieferreihenfolge übernommen (kein Umsortieren/Drehen der Rückseiten).
- Bei Stau werden bereits gescannte Seiten verworfen (Nutzer scannt neu).
- mDNS nur IPv4 und nur über die Standard-Schnittstelle; in Docker-Bridge-Netzen keine Treffer.
- `https`-Scanner: keine CA-Kette, kein Hostname, kein Ablaufdatum – geprüft wird der beim
  Eintragen bestätigte Fingerabdruck des Zertifikats (PR-168). Wer beim Eintragen schon im
  Netzpfad sitzt, wird damit gebunden (Vertrauen beim ersten Kontakt); die Antwort der API zeigt
  den Fingerabdruck zum Vergleich mit dem Gerät. Tauscht der Drucker sein Zertifikat (Werksreset,
  Neuausstellung), muss ein Administrator neu bestätigen. **Bestehende https-Scanner** aus der
  Zeit davor haben keinen Fingerabdruck und liefern `certificate_unconfirmed`, bis sie bestätigt
  oder neu eingetragen sind.
- **SMTP ohne TLS startet an Netzadressen nicht mehr von selbst** (PR-421): bestehende
  Installationen mit `PAPERRUST_SMTP_INTAKE=on` ohne Zertifikat brauchen
  `PAPERRUST_SMTP_INTAKE_ALLOW_PLAINTEXT=on` (oder ein Zertifikat), sonst bleibt der Empfang aus.
- Scan-Aufträge und die Sperre „ein Auftrag je Scanner“ nur im Speicher des HTTP-Prozesses, der
  den Scan gestartet hat (bewusst, keine DB-Tabelle): Neustart → Auftrag weg (Gerät bricht ab bzw.
  läuft leer), `GET`/`cancel` danach 404 `job_unknown` mit Hinweis auf einen Neustart. Im
  Normalbetrieb gibt es genau einen HTTP-Prozess (`paperrust serve`, ein Listener; getrennte
  Worker-Prozesse bedienen keine `/api/x-scan/`-Routen), daher reicht das. Wer mehrere
  HTTP-Prozesse hinter einem Lastverteiler betreibt, braucht für `/api/x-scan/jobs/` feste
  Zuordnung (sticky sessions); sonst 404 bei Status/Abbruch und die Scanner-Sperre wirkt nur je
  Prozess (das Gerät selbst antwortet dann `503`/`409` → `busy`).
- Grenzen 500 Seiten bzw. `PAPERRUST_SCAN_MAX_JOB_MB` werden **nicht** stillschweigend gekappt:
  der ganze Auftrag schlägt fehl, der Nutzer scannt in kleineren Stapeln neu.
- Die Seiten liegen bis zum PDF-Bau im Speicher (kein Auslagern in eine Datei); begrenzt je
  Auftrag durch `PAPERRUST_SCAN_MAX_JOB_MB` und über alle gleichzeitigen Aufträge durch
  `PAPERRUST_SCAN_MAX_TOTAL_MB` (Anrechnung 2-fach, eine Schätzung – kein gemessener Verbrauch;
  das Budget gilt je Prozess wie die Auftragsliste).
- **PR-118 offen:** Auftragsliste, Scanner-Sperre und Speicherbudget sind weiter prozesslokal
  (nächster Punkt); eine gemeinsame Tabelle ist vorgeschlagen, aber nicht umgesetzt.
- SMTP: keine Weiterleitung, keine Zustellberichte (DSN), kein `PIPELINING`, kein `CHUNKING`.
  Ohne Zertifikat Token im Klartext → nur LAN. Im Docker-Bridge-Netz sieht PaperRust oft die
  Gateway-IP statt der Drucker-IP (IP-Listen wirken dann nicht wie gedacht).
- Quelle der SMTP-Dokumente ist `ApiUpload` (nicht `ConsumeFolder`), auch wenn der Drucker vorher in
  den Eingangsordner gescannt hat; Workflows mit Quelle „Eingangsordner“ greifen nicht.
- Grenzen (Fehlversuche, Mengen) leben im Speicher je Prozess.
- **S-1 behoben (Lean-Befund):** `Status::job` vergleicht das letzte Pfadsegment der Job-URL als
  Ganzes. Vorher reichte ein Suffix: bei numerischen Job-IDs passte Job `…/1` auf einen älteren
  Eintrag `…/21`, dessen Zustand (z. B. Abbruch mit Papierstau) dann für den laufenden Job galt.
