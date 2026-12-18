# PaperRust 0.1.4 – Release-Notizen

[English](RELEASE-NOTES-0.1.4.en.md) · Stand 2026-12-18

Eine Sicherheits- und Stabilitätsversion nach [0.1.3](RELEASE-NOTES-0.1.3.md): aktualisierte Bibliotheken (darunter
die Korrektur einer Lücke im mitgelieferten SQLite), die Korrekturen aus einer großen Sicherheits- und
Fehlerprüfung, Schutz vor Überlastung und ein unter Last gefundener Fehler. Bestehende Daten und Dateien
bleiben unverändert; die Datenbank bekommt kleine Ergänzungen, der Suchindex wird einmal neu aufgebaut, und
einiges verhält sich strenger als vorher – siehe [Verhaltensänderungen](#verhaltensänderungen).

## Sicherheit und Bibliotheken

- **SQLite 3.54 (Datenbank-Anbindung sqlx 0.9):** behebt RUSTSEC-2026-0459 – eine präparierte
  SQLite-Datenbank samt `-wal`-Datei konnte das mitgelieferte SQLite nicht initialisierten Speicher liefern
  lassen. Betrifft den Umstieg von paperless-ngx mit SQLite-Datenbank (`paperrust-migrate-db`) und die
  Desktop-App.
- Weitere Updates mit Korrekturen bekannter Lücken: `rsa` 0.10 (RUSTSEC-2023-0071), `curve25519-dalek` 5
  (RUSTSEC-2026-0620), `serde_json` 1.0.157 (RUSTSEC-2026-0649/0650/0659), `lru` 0.18 (RUSTSEC-2026-0253)
  und rund 100 weitere verträgliche Updates.
- **Sicherheits- und Fehlerprüfung:** 466 Befunde, 422 behoben, 36 teilweise, 8 offen (keiner davon
  kritisch). Dazu maschinell geprüfte Beweise (Lean) für alle 40 Server-Crates; die dabei gefundenen Fehler
  sind behoben (Rechtevergabe, leeres Admin-Passwort, Exportnamen, Sync-Fortsetzungsmarke,
  Scanner-Aufträge, Überläufe).

## Neu

- **Schutz vor Überlastung:** Grenzen für Verbindungen insgesamt und je Adresse, gleichzeitige Anfragen,
  langsame Clients, Anfrage-Inhalte, HTTP/2 und WebSockets; über einer Grenze antwortet der Server mit 503
  und `Retry-After`, statt für alle langsam zu werden. Datenbank-Anweisungen haben ein Zeitlimit
  (`PAPERRUST_DB_STATEMENT_TIMEOUT`, `PAPERRUST_DB_IDLE_IN_TRANSACTION_TIMEOUT`), und neue Dokumente werden
  abgelehnt, solange die Platte fast voll ist (`PAPERRUST_MIN_FREE_BYTES`). Empfehlungen für einen
  Reverse-Proxy: [Sicherheit](user/security.md#overload).
- **KI-Abschrift in Stufen:** `PAPERRUST_AI_VISION_MODE` – aus, nur unsichere Zeilen, ganze Seite wenn
  unsicher, oder immer (ersetzt `PAPERRUST_AI_VISION_WHEN`, das weiter funktioniert).

## Behoben

- **Massenänderungen zusammen mit Workflows:** Änderten eine Massenänderung und ein Workflow „Dokument
  geändert“ gleichzeitig Tags, konnte die Datenbank einen davon als Deadlock abbrechen, und die Nacharbeit
  der Massenänderung schlug fehl. Der Schritt wird jetzt wiederholt. Gefunden im Lasttest vom Dezember 2026:
  268 921 Anfragen samt 3-Stunden-Dauerlauf, nach der Korrektur 0 Server-Fehler
  ([Dauertest](https://paperrust.org/de/benchmark/dauertest/#dezember-2026)).

## Verhaltensänderungen

Diese Version enthält die Korrekturen aus einer Sicherheitsprüfung. Einiges ist dadurch strenger als vorher.
Wer aktualisiert, geht diese Liste einmal durch. Die neuen Einstellungen stehen in der
[Konfiguration](user/configuration.md).

**Das kann nach dem Update einen Handgriff brauchen**

- **Suchindex wird einmal neu aufgebaut:** Die neue Suchbibliothek (tantivy 0.27) nutzt einen neueren
  Wortstamm-Algorithmus. Beim ersten Start baut PaperRust den Suchindex selbst neu auf; bis er fertig ist,
  findet die Suche weniger oder keine Dokumente. Bei vielen Dokumenten dauert das einige Minuten.
- **Anmeldung über SSO (OIDC/OAuth) nur noch über HTTPS:** PaperRust spricht mit dem Anbieter nur über
  `https://`. Ein Anbieter, der im eigenen Netz über `http://` läuft, geht erst wieder mit
  `PAPERRUST_SOCIALACCOUNT_ALLOW_INSECURE_HTTP=true` (ein Anbieter auf demselben Rechner geht ohne). Zusätzlich
  muss das ID-Token ein Ablaufdatum (`exp`) haben, und die Benutzerauskunft des Anbieters muss dieselbe
  Kennung (`sub`) nennen wie das ID-Token.
- **Scanner-Empfang (SMTP) ohne Zertifikat startet nicht mehr:** Lauscht der Empfang an einer Netzadresse
  (Standard `0.0.0.0:2525`), braucht er ein Zertifikat (`PAPERRUST_SMTP_INTAKE_TLS_CERT` und `_TLS_KEY`) und
  nimmt Anmeldung und Dokumente dann nur verschlüsselt an. Für Geräte ohne TLS gibt es den Schalter
  `PAPERRUST_SMTP_INTAKE_ALLOW_PLAINTEXT=on` – bewusst und nur im eigenen Netz. Das betrifft auch ältere
  Kopien von `docker/docker-compose.smtp-intake.yml`. Fehlt beides, bleibt nur der Empfang aus; der Grund
  steht im Protokoll, der Rest läuft normal. ([Scanner](user/scanner.md))
- **E-Mail-Versand meldet sich nicht mehr unverschlüsselt an:** Mails aus Workflows und der Versand von
  Dokumenten melden sich am Mailserver nur noch über eine verschlüsselte Verbindung an
  (`PAPERRUST_EMAIL_USE_TLS` oder `PAPERRUST_EMAIL_USE_SSL`). Mit Benutzer und Passwort, aber ohne
  Verschlüsselung schlägt der Versand mit einer klaren Meldung fehl. Ausnahme: Mailserver auf demselben Rechner.
- **Scanner mit `https` einmal bestätigen:** PaperRust merkt sich das Zertifikat eines `https`-Scanners und
  spricht nur noch mit genau diesem. Bereits eingetragene `https`-Scanner haben noch keines und sind erst
  wieder nutzbar, nachdem ein Superuser unter Administration → Scanner einmal «Zertifikat bestätigen»
  gewählt hat. Zeigt ein Gerät später ein anderes Zertifikat, bricht der Scan ab, bis es bestätigt ist.
- **Texterkennung in der Cloud (Remote-OCR) nur über `https://`:** `http://` geht nur noch zu diesem Rechner.
- **KI mit zwei Anbietern:** Der Chat-Schlüssel (`PAPERRUST_AI_LLM_API_KEY`) geht nur noch dann auch an den
  Embedding-Dienst, wenn beide Adressen zum selben Server gehören (gleiches Schema, gleicher Host, gleicher
  Port). Wer Chat und Embeddings bei zwei Anbietern hat, trägt `PAPERRUST_AI_LLM_EMBEDDING_API_KEY` ein.
- **NAS- und CasaOS-Vorlagen ohne Standard-Geheimnisse:** Die Vorlagen unter `docker/nas/` liefern
  `PAPERRUST_SECRET_KEY`, das Datenbank-Passwort und `PAPERRUST_ADMIN_PASSWORD` leer aus; ohne eigene Werte
  startet der Stack nicht. Das Docker-Image lehnt auch Platzhalter wie `change-me` ab. Die CasaOS-App aus dem
  App-Store hat kein Standard-Login mehr: Benutzer `admin`, das Passwort wird beim ersten Start einer neuen
  Installation erzeugt und steht in `data/initial-admin-password.txt`. Bestehende Installationen behalten
  ihre Werte.
- **Umzugswerkzeug `paperrust-migrate-db`:** `--api-url` muss `https://` sein; `http://` geht nur zu diesem
  Rechner (`127.0.0.1`, `[::1]`, `localhost`). Eine Adresse wie `http://webserver:8000` in einem Docker-Netz
  ist jetzt ein falscher Aufruf. Eine SQLite-Quelle mit offener `-wal`-Datei wird abgelehnt (paperless-ngx
  vorher stoppen). Beim Kopieren der Dateien wird eine gleich grosse, aber inhaltlich andere Zieldatei
  ersetzt statt behalten.
- **Datenbank:** Es kommen sieben kleine Ergänzungen dazu (neue Tabellen und Spalten, bestehende Daten bleiben
  unverändert). Server ohne Docker: nach dem Update einmal `paperrust manage migrate`.
- **Änderungsprotokoll hinter einem Reverse Proxy:** Die Adresse im Änderungsprotokoll (Audit-Log) stammt
  nur noch dann aus `X-Forwarded-For`, wenn der Proxy in `PAPERRUST_TRUSTED_PROXIES` steht. Ohne diese
  Einstellung steht dort ab jetzt die Adresse des Proxys. Wer die echten Client-Adressen sehen will, trägt
  die Adresse seines Proxys dort ein. Außerdem nennt das Protokoll jetzt auch bei Anmeldung mit API-Token
  oder Benutzername/Passwort den Benutzer (vorher blieb das Feld leer).
- **Suchindex ohne eingestellten Datenordner:** Ist weder der Datenordner noch der Ordner des Suchindex
  eingestellt, nutzt jetzt auch die Hintergrundarbeit `<BASE_DIR>/data/index` – denselben Ordner, in dem die
  Suche liest (`BASE_DIR` = `PAPERRUST_BASE_DIR`, sonst das Arbeitsverzeichnis). Vorher schrieb sie nach
  `../data/index`, also in einen anderen Ordner als den durchsuchten. Wer so betrieben hat, baut den Index
  einmal neu auf: `paperrust manage document_index reindex`. Der alte Ordner bleibt liegen und kann weg.
- **Sicherungen (Ransomware-Schutz):** Datenbank-Sicherungen aus dieser Version kann eine ältere
  PaperRust-Version nicht wiederherstellen; sie bricht ab, bevor sie etwas ändert. Wiederherstellen also mit
  derselben oder einer neueren Version. Mit Object Lock muss `PAPERRUST_BACKUP_S3_LOCK_DAYS` zwischen 1 und
  36500 liegen; ein anderer Wert ist jetzt ein Fehler (vorher wurden stillschweigend 30 Tage genommen). Beim
  Wiederherstellen leert PaperRust nur noch die Tabellen aus der Sicherung; hängt an ihnen eine andere
  Tabelle mit Inhalt, bricht es vor jeder Änderung ab und nennt sie.

**Neue Grenzen (mit Standardwert, alle einstellbar)**

- **Hochladen (neues Dokument oder neue Version):** höchstens 2 GiB je Upload
  (`PAPERRUST_UPLOAD_MAX_BYTES`, `0` = ohne Grenze; vorher gab es keine Grenze), höchstens 4 Uploads
  gleichzeitig (`PAPERRUST_UPLOAD_PARALLEL`); weitere warten. Eingangsordner und Mail-Abruf sind nicht
  betroffen.
- **Sammel-Download (ZIP):** höchstens 8 GiB ausgewählte Dateien je Archiv
  (`PAPERRUST_BULK_DOWNLOAD_MAX_BYTES`, darüber eine Fehlermeldung «weniger Dokumente wählen») und 2 Archive
  gleichzeitig (`PAPERRUST_BULK_DOWNLOAD_MAX_PARALLEL`; weitere warten bis zu 30 Sekunden, dann «später
  nochmal»).
- **Mehrseitige TIFF-Dateien:** zusammen höchstens 2048 MB entpackt (`PAPERRUST_OCR_MAX_TIFF_DECODE_MB`).
- **PDF-Werkzeug:** nur so viele Läufe gleichzeitig, wie Kerne und Speicher hergeben, höchstens 8
  (`PAPERRUST_PDFTOOL_MAX_PARALLEL`). Weitere warten.
- **Scannen-Knopf:** Alle laufenden Scans teilen sich einen Speichervorrat (`PAPERRUST_SCAN_MAX_TOTAL_MB`,
  Standard das Doppelte der Grenze je Scan). Ist er aufgebraucht, endet ein Scan mit «Server ausgelastet».
- **Mail-Abruf:** Mails über 128 MiB werden nicht abgeholt und bleiben im Postfach.
- **Offene Verbindungen:** höchstens 2048 gleichzeitig (`PAPERRUST_MAX_CONNECTIONS`); weitere warten, bis
  eine frei wird.
- **MCP `add_document`:** Inhalte, die direkt im Aufruf mitkommen, sind auf 1 769 472 Bytes begrenzt. Ein
  grösserer Wert in `PAPERRUST_AI_MCP_MAX_UPLOAD_BYTES` gilt nur für Dateien, die PaperRust per Adresse abholt.

**Rechte und Konten**

- **Benutzer löschen:** Was dem gelöschten Konto gehört (Dokumente, Tags, Korrespondenten, Dokumenttypen,
  Speicherpfade, gespeicherte Ansichten, Freigabelinks, Mailkonten und -regeln), geht an das Konto, das
  löscht – nicht mehr an «niemand». Löscht sich jemand selbst, geht es an den aktiven Superuser mit der
  kleinsten Nummer; gibt es keinen, wird das Löschen abgelehnt. Ausnahmen: Hat das übernehmende Konto schon
  ein Objekt mit demselben Namen, bleibt das alte ohne Besitzer; Ordner werden wie bisher «für alle».
- **Geräte-Token:** Wer mit einem Geräte-Token angemeldet ist, sieht im Profil kein API-Token mehr und kann
  damit weder ein API-Token erzeugen noch das eigene Passwort ändern. Dafür mit dem Passwort anmelden.
- **Benutzer verwalten ohne Superuser-Recht:** Man kann einem Konto nur Gruppen geben, in denen man selbst
  ist, und nur Rechte, die man selbst hat.
- **Zwei-Faktor-Anmeldung:** TOTP-Schlüssel mit weniger als 16 Zeichen (Base32) gelten nicht mehr als zweiter
  Faktor. Übliche Authenticator-Apps sind nicht betroffen.
- **Remote-User-Kopf:** Ist nur der Schalter für die Oberfläche an (`PAPERRUST_ENABLE_HTTP_REMOTE_USER`),
  wird der Kopf auf Pfaden mit `/api/` nicht mehr ausgewertet, wie bei paperless-ngx. Für die API braucht es
  `PAPERRUST_ENABLE_HTTP_REMOTE_USER_API`.
- **Einlesen, Tags aus Barcodes:** Ein Dokument mit Besitzer bekommt nur noch dessen eigenes Tag oder ein Tag
  ohne Besitzer, nie das gleichnamige private Tag eines anderen Benutzers. Für Dokumente ohne Besitzer bleibt
  alles wie bisher; strenger geht es mit `PAPERRUST_CONSUMER_UNOWNED_PUBLIC_ONLY`.

**Kommandozeile und Desktop**

- **`manage settings`:** Geheime Eingaben kommen aus einer Datei oder der Umgebung statt von der
  Kommandozeile: `--passphrase-file`, `--old-secret-key-file`, `set KEY --value-file` (`-` =
  Standardeingabe), `PAPERRUST_SETTINGS_PASSPHRASE`, `PAPERRUST_OLD_SECRET_KEY`. Die alten Optionen gehen
  weiter, mit Warnung. `export --format env` zusammen mit einer Passphrase wird abgelehnt (dieses Format lässt
  sich nicht verschlüsseln). Ein Import verlangt eine Datei im Format dieser Version (`version: 1`).
- **`document_exporter --delete`:** wird abgelehnt, wenn das Ziel ein Ordner von PaperRust ist oder einen
  enthält (Originale, Archiv, Vorschaubilder, Eingangsordner, Suchindex, Papierkorb, Daten- oder
  Medienordner).
- **Desktop-App:** «Bestehende Datenbank übernehmen» wird abgelehnt, wenn die lokale Datenbank schon Inhalt
  hat; vor dem Ersetzen entsteht immer eine Sicherung unter `backups/…-vor-datenbank-umzug`. Der
  Windows-Installer installiert nicht in einen Ordner, der schon fremde Unterordner namens `light`, `static`,
  `pgsql`, `tesseract`, `pdfium` oder `fonts` enthält. Die Offline-Kopie eines Server-Profils wird bei der
  nächsten Anmeldung einmal neu geladen, wenn sie noch keinem Konto fest zugeordnet ist.

**Für Programme, die die API nutzen**

- **Workflows:** Die Passwörter einer Aktion und die Werte der Webhook-Köpfe kommen in jeder Antwort als
  `**********` zurück, nicht mehr im Klartext. Wer die Maske unverändert zurückschickt, behält den
  gespeicherten Wert; eine Maske, die sich keinem gespeicherten Wert zuordnen lässt, ergibt 400. Adresse,
  Parameter und Inhalt eines Webhooks werden nicht maskiert.
- Dateien, die kein PDF sind, kommen mit dem Kopf `Content-Security-Policy: sandbox`.
- `POST /api/documents/selection_data/` antwortet für fremde wie für fehlende Dokumente mit 400 (vorher 403
  für fremde).
- In API v2 ist `document_count` ohne das Recht «Dokumente ansehen» `null`.

## Bekannte Grenzen

Wie in [0.1.3](RELEASE-NOTES-0.1.3.md#bekannte-grenzen).

## Update

- Server ohne Docker (Linux-Paket, `tar.gz`): nach dem Update einmal `paperrust manage migrate` ausführen.
  Docker, die Desktop-App und der FreeBSD-Dienst machen das beim Start selbst.
- Docker: Image auf `ghcr.io/paperrust/paperrust:0.1.4` setzen und neu starten.
- Desktop/Linux-Paket: neues Paket installieren. Wie immer vorher sichern.
- Wer von 0.1.2 oder älter kommt: zusätzlich die Notizen von [0.1.3](RELEASE-NOTES-0.1.3.md) lesen.
