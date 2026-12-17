# Sicherheit

[English](en/security.md) · [Übersicht](README.md)

Maßstab von PaperRust: **nicht unsicherer als paperless-ngx v3.4.2**, wo möglich strenger. Rechte,
Anmeldung und Sitzungen verhalten sich wie upstream (Django/DRF/allauth/guardian nachgebaut und
gegen Django geprüft). Sicherheitslücken bitte vertraulich melden: [SECURITY.md](../../SECURITY.md).

<a id="deployment"></a>

## Betrieb

- **Nur Loopback als Standard:** PaperRust lauscht auf `127.0.0.1:8080`. Eine andere Adresse muss
  ausdrücklich in `PAPERRUST_BIND` stehen (Warnung im Log). Für Zugriff aus dem Netz einen Reverse
  Proxy mit **TLS** davorsetzen.
- **`PAPERRUST_SECRET_KEY`** lang und zufällig setzen und geheim halten; er signiert Sitzungen,
  CSRF und Freigabelinks. Gleicher Schlüssel wie bisher, wenn eine paperless-ngx-Datenbank
  weiterverwendet wird.
- **`PAPERRUST_URL`, `PAPERRUST_ALLOWED_HOSTS`, `PAPERRUST_CSRF_TRUSTED_ORIGINS`** wie bei
  paperless-ngx setzen ([Konfiguration](configuration.md#hosting-and-security)).
- **Datenbank:** eigener Benutzer mit eigenem Passwort, PostgreSQL nicht öffentlich erreichbar.
  Die Desktop-App erzeugt ein zufälliges 32-Zeichen-Passwort (SCRAM) und bindet nur an `127.0.0.1`.
- **Mehrbenutzer-Rechner:** andere lokale Benutzer erreichen `127.0.0.1` ebenfalls – die Anmeldung
  (mit MFA möglich) schützt die Oberfläche. Die Desktop-App meldet nur das eigene Windows-Konto
  automatisch an: ein Zufallsschlüssel je Start im Datenordner (nur für dieses Konto lesbar), gültig
  nur für Verbindungen von `127.0.0.1`/`::1`, Fehlversuche gedrosselt
  ([Anmeldung in der Desktop-App](installation.md#desktop-login)).
- **Proxy-Header:** Drosselungen werten `X-Forwarded-For` wie DRF aus. Den äußeren Reverse Proxy
  so einstellen, dass er fremde `X-Forwarded-For`-Werte ersetzt.

<a id="overload"></a>

## Schutz vor Überlastung

**Was der Server selbst begrenzt** (alle Werte wirken nach Neustart, siehe
[Konfiguration](configuration.md#paperrust_max_connections)):

- Offene Verbindungen gesamt: `PAPERRUST_MAX_CONNECTIONS` (2048). Darüber bekommt eine neue
  Verbindung kurz 503 und wird geschlossen. 8 Plätze bleiben für Aufrufe vom eigenen Rechner frei,
  damit die Gesundheitsprüfung `/__rs/health` immer durchkommt.
- Offene Verbindungen je Client-Adresse: `PAPERRUST_MAX_CONNECTIONS_PER_IP` (128; IPv6 je /64).
  Aufrufe vom eigenen Rechner und `PAPERRUST_TRUSTED_PROXIES` sind ausgenommen.
- Gleichzeitig bearbeitete Anfragen: `PAPERRUST_MAX_REQUESTS_IN_FLIGHT` (512). Darüber sofort 503
  mit `Retry-After: 1`. Speichernde Anfragen zählen, bis sie fertig sind, auch wenn der Client weg ist.
- Langsame Clients: das erste Byte muss nach 10 s da sein, die Kopfzeilen nach 15 s; eine
  Verbindung ohne Datenverkehr wird nach 90 s geschlossen (solange keine Anfrage in Arbeit ist).
  Anfrage-Körper und Uploads: höchstens 60 s Pause am Stück und im Schnitt mindestens
  `PAPERRUST_BODY_MIN_RATE` (16 KiB/s) nach den ersten 60 s.
- HTTP/2: höchstens 64 gleichzeitige Anfragen je Verbindung, Ping alle 30 s.
- Status-WebSocket: höchstens 16 je Konto, Nachrichten des Clients höchstens 4 KiB, ein Client, der
  10 s lang nichts annimmt, wird getrennt.

**Was bei Erreichbarkeit aus dem Internet davor gehört** (Reverse Proxy):

- **TLS** (HTTPS) mit gültigem Zertifikat.
- **Grenzen je Adresse:** Verbindungen je Client und eine Ratenbegrenzung für `/api/token/`,
  `/accounts/login/` und `/share/`.
- **Zeitgrenzen für Clients:** für Kopfzeilen, Anfrage-Körper und das Senden der Antwort.
- **`PAPERRUST_TRUSTED_PROXIES`** auf die Adresse des Proxys setzen, damit Anmeldedrossel und
  Protokoll die echte Client-Adresse sehen.

Beispiel für nginx (gekürzt; Zertifikat und übliche Proxy-Zeilen ergänzen):

```nginx
limit_conn_zone $binary_remote_addr zone=perip:10m;
limit_req_zone  $binary_remote_addr zone=login:10m rate=30r/m;

server {
    listen 443 ssl;
    http2 on;
    server_name docs.example.org;

    client_header_timeout 15s;
    client_body_timeout   60s;
    send_timeout          60s;
    client_max_body_size  2g;
    limit_conn perip 64;

    proxy_set_header Host              $host;
    proxy_set_header X-Forwarded-For   $remote_addr;   # ersetzen, nicht anhängen
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_http_version 1.1;
    proxy_read_timeout 120s;

    location ~ ^/(api/token/|accounts/login/|share/) {
        limit_req zone=login burst=20 nodelay;
        proxy_pass http://127.0.0.1:8000;
    }
    location /ws/status/ {
        proxy_set_header Upgrade    $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_pass http://127.0.0.1:8000;
    }
    location / {
        proxy_request_buffering off;
        proxy_pass http://127.0.0.1:8000;
    }
}
```

Dazu `PAPERRUST_TRUSTED_PROXIES=127.0.0.1` in der Umgebung von PaperRust. Angriffe, die schlicht
die Leitung mit Datenmenge fluten, kann kein Server abwehren; dagegen hilft nur der Netzbetreiber
oder ein vorgeschalteter Schutzdienst.

<a id="accounts"></a>

## Anmeldung und Rechte

- Passwörter mit PBKDF2-SHA256 wie Django; Anmeldedrossel, TOTP-MFA mit Replay-Sperre,
  Passwort-Zurücksetzen, OpenID Connect (State je Sitzung, PKCE, Prüfung von iss/aud/exp wie allauth).
- Rechte (global und je Objekt) werden **immer serverseitig** geprüft, auch für Suche, Vorschläge,
  KI und MCP. Filter aus Anfrageparametern können Rechte nicht umgehen.
- Fehlermeldungen und Protokolle enthalten keine Passwörter, Tokens oder Interna.

<a id="files"></a>

## Dateien, Import, ausgehende Verbindungen

- **Pfade:** Speicherpfad-Vorlagen und Dateioperationen bleiben unter den Medienordnern (Quelle und
  Ziel geprüft, `..`, `\`, NUL abgelehnt).
- **Import strenger als upstream:** Dateinamen im Manifest müssen relativ und innerhalb der
  Medienordner bleiben, verwiesene Dateien innerhalb des Importordners; Symlinks werden nicht
  verfolgt; ZIP-Grenzen gegen Zip-Bomben (`PAPERRUST_IMPORT_MAX_UNZIPPED_BYTES`) und
  ZIP64-Prüfungen; PBKDF2-Parameter begrenzt. Exporte aus fremder Hand trotzdem nur bewusst einlesen.
- **Uploads** werden gestreamt; Größengrenzen für Nicht-Datei-Daten wie Django (2,5 MiB).
- **Ausgehende Ziele** (Webhooks, Remote-OCR, LLM-Endpunkte) werden wie upstream geprüft; Webhooks
  nur `http`/`https`.
- **Pickle** wird nirgends aus nicht vertrauenswürdigen Quellen gelesen; der Klassifikator hat ein
  eigenes Format.

<a id="ai"></a>

## KI

Dokumentinhalt gilt als nicht vertrauenswürdig; automatische KI-Verarbeitung darf nur vorschlagen
und zuordnen, hat Mengengrenzen und protokolliert jede Änderung. MCP mit Ratenbegrenzung vor der
Token-Prüfung. Details: [KI → Sicherheit](ai.md#security).

<a id="reviews"></a>

## Prüfungen

- Unabhängige Sicherheitsprüfung (Stand 2026-11-08): 0 kritisch, 2 hoch, 6 mittel, 20 niedrig; alle
  hohen und mittleren Befunde sind behoben.
- Zweite unabhängige Code-Prüfung vor der Freigabe (2026-11-19,
  [Bericht](../../results/release/review/security-2026-11-19.md)): keine kritischen oder hohen
  Befunde; die mittleren und niedrigen Befunde sind behoben.
- Sicherheits-Testsuite gegen Django und PaperRust: `tests/security/` (Authentifizierung, CSRF,
  Header, Datenlecks, Rechte, Pfad-Traversal, Ratenbegrenzung).
- Paritätstests: gleiche Statuscodes und Antworten wie Django, auch für verweigerte Zugriffe.
