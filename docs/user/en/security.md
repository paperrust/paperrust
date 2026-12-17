# Security

[Deutsch](../security.md) · [Documentation overview](README.md)

PaperRust's standard: **not less secure than paperless-ngx v3.4.2**, stricter where possible.
Permissions, login and sessions behave as upstream (Django/DRF/allauth/guardian re-implemented and
checked against Django). Please report vulnerabilities confidentially: [SECURITY.md](../../../SECURITY.md).

<a id="deployment"></a>

## Deployment

- **Loopback by default:** PaperRust listens on `127.0.0.1:8080`. Any other address must be set
  explicitly in `PAPERRUST_BIND` (warning in the log). For network access put a reverse proxy with
  **TLS** in front.
- **`PAPERRUST_SECRET_KEY`**: long, random, secret; it signs sessions, CSRF and share links. Keep the
  previous key when reusing a paperless-ngx database.
- **`PAPERRUST_URL`, `PAPERRUST_ALLOWED_HOSTS`, `PAPERRUST_CSRF_TRUSTED_ORIGINS`** as for paperless-ngx
  ([Configuration](configuration.md#hosting-and-security)).
- **Database:** own user with own password, PostgreSQL not publicly reachable. The desktop app creates
  a random 32-character password (SCRAM) and binds to `127.0.0.1` only.
- **Multi-user computers:** other local users can reach `127.0.0.1` too – the login (MFA possible)
  protects the UI. The desktop app signs in only your own Windows
  account automatically: a random key per start in the data folder (readable by that account only),
  valid only for connections from `127.0.0.1`/`::1`, failed attempts throttled
  ([signing in to the desktop app](installation.md#desktop-login)).
- **Proxy headers:** throttling evaluates `X-Forwarded-For` like DRF. Configure the outer reverse
  proxy to replace client-supplied `X-Forwarded-For` values.

<a id="overload"></a>

## Protection against overload

**What the server limits itself** (all values take effect after a restart, see
[Configuration](configuration.md#paperrust_max_connections)):

- Open connections in total: `PAPERRUST_MAX_CONNECTIONS` (2048). Beyond that a new connection briefly
  gets a 503 and is closed. 8 slots stay free for callers on the same machine, so the health check
  `/__rs/health` always gets in.
- Open connections per client address: `PAPERRUST_MAX_CONNECTIONS_PER_IP` (128; IPv6 per /64).
  Callers on the same machine and `PAPERRUST_TRUSTED_PROXIES` are exempt.
- Requests handled at the same time: `PAPERRUST_MAX_REQUESTS_IN_FLIGHT` (512). Beyond that a 503
  with `Retry-After: 1` at once. Saving requests count until they are finished, even if the client
  has gone.
- Slow clients: the first byte must arrive within 10 s, the request headers within 15 s; a
  connection without traffic is closed after 90 s (while no request is being handled). Request
  bodies and uploads: at most 60 s of pause at a time and on average at least
  `PAPERRUST_BODY_MIN_RATE` (16 KiB/s) after the first 60 s.
- HTTP/2: at most 64 concurrent requests per connection, ping every 30 s.
- Status WebSocket: at most 16 per account, client messages at most 4 KiB, a client that takes
  nothing for 10 s is disconnected.

**What belongs in front when reachable from the internet** (reverse proxy):

- **TLS** (HTTPS) with a valid certificate.
- **Per-address limits:** connections per client and a request rate limit for `/api/token/`,
  `/accounts/login/` and `/share/`.
- **Client timeouts:** for headers, request bodies and sending the response.
- **`PAPERRUST_TRUSTED_PROXIES`** set to the proxy's address, so login throttling and the log see
  the real client address.

Example for nginx (shortened; add the certificate and your usual proxy lines):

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
    proxy_set_header X-Forwarded-For   $remote_addr;   # replace, do not append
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

Plus `PAPERRUST_TRUSTED_PROXIES=127.0.0.1` in PaperRust's environment. Attacks that simply flood the
line with traffic cannot be fended off by any server; that is the job of the network provider or an
upstream protection service.

<a id="accounts"></a>

## Login and permissions

- Passwords with PBKDF2-SHA256 like Django; login throttling, TOTP MFA with replay protection,
  password reset, OpenID Connect (state per session, PKCE, iss/aud/exp checks as in allauth).
- Permissions (global and per object) are **always checked server-side**, also for search,
  suggestions, AI and MCP. Filters from request parameters cannot bypass permissions.
- Error messages and logs contain no passwords, tokens or internals.

<a id="files"></a>

## Files, import, outgoing connections

- **Paths:** storage-path templates and file operations stay inside the media folders (source and
  target checked; `..`, `\`, NUL rejected).
- **Import stricter than upstream:** file names in the manifest must be relative and stay inside the
  media folders, referenced files inside the import folder; symlinks are not followed; ZIP limits
  against zip bombs (`PAPERRUST_IMPORT_MAX_UNZIPPED_BYTES`) and ZIP64 checks; PBKDF2 parameters bounded.
  Still import exports from third parties only deliberately.
- **Uploads** are streamed; size limits for non-file data as in Django (2.5 MiB).
- **Outgoing targets** (webhooks, remote OCR, LLM endpoints) are validated as upstream; webhooks only
  `http`/`https`.
- **Pickle** is never read from untrusted sources; the classifier uses its own format.

<a id="ai"></a>

## AI

Document content is untrusted; automatic AI processing may only suggest and assign, has quantity limits
and logs every change. MCP rate limiting happens before the token check. Details:
[AI → Security](ai.md#security).

<a id="reviews"></a>

## Reviews

- Independent security review (2026-11-08): 0 critical, 2 high, 6 medium, 20 low; all high and
  medium findings are fixed.
- Second independent code review before the release (2026-11-19,
  [report](../../../results/release/review/security-2026-11-19.md), German): no critical or high
  findings; the medium and low findings are fixed.
- Security test suite against Django and PaperRust: `tests/security/` (authentication, CSRF, headers,
  leaks, permissions, path traversal, rate limiting).
- Parity tests: same status codes and responses as Django, including denied access.
