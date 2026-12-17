# PaperRust 0.1.3 – Release notes

[Deutsch](RELEASE-NOTES-0.1.3.md) · As of 2026-11-23

A small release after [0.1.2](RELEASE-NOTES-0.1.2.en.md): faster batch imports without making single documents
slower, plus the fixes from a security review. Existing data and files stay unchanged; the database gets
small additions, and some things behave more strictly than before – see
[Behaviour changes](#behaviour-changes).

## New

- **Several documents at once with a shared core pool (now the default):** all documents share the CPU cores page
  by page. A document on its own gets all cores; when several arrive, the cores are redistributed after every page.
  Measured on 3 cores (NAS, like a Raspberry Pi 5): a single 8-page scan 15.5 s as before, OCR of 30 scans in a
  batch 55 instead of 95 seconds, no errors. For one document at a time set `PAPERRUST_TASK_WORKERS=1`.
- **Containers with a memory limit:** PaperRust follows the container's memory limit (cgroup v1/v2) instead of the
  whole machine's memory, so it doesn't start too much at once.
- The startup message shows the number of tasks and the size of the shared core pool.

## Behaviour changes

This release contains the fixes from a security review. Some things are stricter than before. If you
update, go through this list once. The new settings are described in the
[configuration](user/en/configuration.md).

**These may need a step after updating**

- **Sign-in through SSO (OIDC/OAuth) over HTTPS only:** PaperRust talks to the provider over `https://`
  only. A provider that runs over `http://` in your own network works again only with
  `PAPERRUST_SOCIALACCOUNT_ALLOW_INSECURE_HTTP=true` (a provider on the same machine works without it). In
  addition the ID token must carry an expiry (`exp`), and the provider's user info must name the same
  subject (`sub`) as the ID token.
- **Scanner receiving (SMTP) no longer starts without a certificate:** when the receiver listens on a network
  address (default `0.0.0.0:2525`), it needs a certificate (`PAPERRUST_SMTP_INTAKE_TLS_CERT` and `_TLS_KEY`)
  and then accepts login and documents only encrypted. For devices without TLS there is the switch
  `PAPERRUST_SMTP_INTAKE_ALLOW_PLAINTEXT=on` – a deliberate choice, only in your own network. This also
  affects older copies of `docker/docker-compose.smtp-intake.yml`. With neither, only the receiver stays off;
  the log gives the reason, everything else runs normally. ([Scanners](user/en/scanner.md))
- **Sending email no longer logs in unencrypted:** emails from workflows and sending documents log in to the
  mail server only over an encrypted connection (`PAPERRUST_EMAIL_USE_TLS` or `PAPERRUST_EMAIL_USE_SSL`).
  With user and password but without encryption, sending fails with a clear message. Exception: a mail server
  on the same machine.
- **Confirm `https` scanners once:** PaperRust remembers the certificate of an `https` scanner and only talks
  to exactly that one. `https` scanners added earlier have none yet and can be used again only after a
  superuser has chosen "Confirm certificate" once under Administration → Scanners. If a device later shows a
  different certificate, scanning stops until it is confirmed.
- **Cloud text recognition (remote OCR) over `https://` only:** `http://` now only works to this machine.
- **AI with two providers:** the chat key (`PAPERRUST_AI_LLM_API_KEY`) is sent to the embedding service only
  when both addresses belong to the same server (same scheme, same host, same port). If chat and embeddings
  are with two providers, enter `PAPERRUST_AI_LLM_EMBEDDING_API_KEY`.
- **NAS and CasaOS templates without default secrets:** the templates in `docker/nas/` ship
  `PAPERRUST_SECRET_KEY`, the database password and `PAPERRUST_ADMIN_PASSWORD` empty; without your own values
  the stack does not start. The Docker image also refuses placeholders such as `change-me`. The CasaOS app
  from the app store no longer has a default login: user `admin`, the password is created on the first start
  of a new installation and is stored in `data/initial-admin-password.txt`. Existing installations keep
  their values.
- **Migration tool `paperrust-migrate-db`:** `--api-url` must be `https://`; `http://` only works to this
  machine (`127.0.0.1`, `[::1]`, `localhost`). An address like `http://webserver:8000` in a Docker network is
  now a wrong call. A SQLite source with an open `-wal` file is refused (stop paperless-ngx first). When
  files are copied, a target file of the same size but different content is replaced instead of kept.
- **Database:** seven small additions arrive (new tables and columns, existing data stays unchanged). Servers
  without Docker: run `paperrust manage migrate` once after updating.
- **Change log behind a reverse proxy:** the address in the change log (audit log) is taken from
  `X-Forwarded-For` only if the proxy is listed in `PAPERRUST_TRUSTED_PROXIES`. Without that setting the
  log now shows the address of the proxy. To see the real client addresses, enter the address of your proxy
  there. The log now also names the user for requests signed in with an API token or user name and
  password (the field used to stay empty).
- **Search index without a configured data folder:** If neither the data folder nor the search index folder
  is set, the background work now also uses `<BASE_DIR>/data/index` – the folder the search reads from
  (`BASE_DIR` = `PAPERRUST_BASE_DIR`, otherwise the working directory). Before, it wrote to `../data/index`,
  a different folder from the one searched. If you ran it that way, rebuild the index once:
  `paperrust manage document_index reindex`. The old folder stays behind and can be removed.
- **Backups (ransomware protection):** an older PaperRust version cannot restore database backups made by
  this version; it stops before changing anything. So restore with the same or a newer version. With Object
  Lock, `PAPERRUST_BACKUP_S3_LOCK_DAYS` must be between 1 and 36500; any other value is now an error (before,
  30 days were used silently). When restoring, PaperRust only empties the tables from the backup; if another
  table with content depends on them, it stops before any change and names it.

**New limits (with a default, all adjustable)**

- **Uploading (a new document or a new version):** at most 2 GiB per upload (`PAPERRUST_UPLOAD_MAX_BYTES`,
  `0` = no limit; before there was no limit), at most 4 uploads at the same time
  (`PAPERRUST_UPLOAD_PARALLEL`); further ones wait. The consumption folder and mail fetching are not
  affected.
- **Bulk download (ZIP):** at most 8 GiB of selected files per archive (`PAPERRUST_BULK_DOWNLOAD_MAX_BYTES`,
  above it an error asking to select fewer documents) and 2 archives at the same time
  (`PAPERRUST_BULK_DOWNLOAD_MAX_PARALLEL`; further ones wait up to 30 seconds, then "try again later").
- **Multi-page TIFF files:** at most 2048 MB unpacked in total (`PAPERRUST_OCR_MAX_TIFF_DECODE_MB`).
- **PDF tool:** only as many runs at once as cores and memory allow, at most 8
  (`PAPERRUST_PDFTOOL_MAX_PARALLEL`). Further runs wait.
- **Scan button:** all running scans share one memory budget (`PAPERRUST_SCAN_MAX_TOTAL_MB`, by default twice
  the limit per scan). When it is used up, a scan ends with "server busy".
- **Mail fetching:** mails larger than 128 MiB are not fetched and stay in the mailbox.
- **Open connections:** at most 2048 at the same time (`PAPERRUST_MAX_CONNECTIONS`); further ones wait
  until one is free.
- **MCP `add_document`:** content sent inside the call itself is limited to 1,769,472 bytes. A larger value in
  `PAPERRUST_AI_MCP_MAX_UPLOAD_BYTES` only applies to files PaperRust fetches from an address.

**Permissions and accounts**

- **Deleting a user:** what the deleted account owns (documents, tags, correspondents, document types,
  storage paths, saved views, share links, mail accounts and rules) goes to the account that deletes it – no
  longer to "nobody". If someone deletes their own account, it goes to the active superuser with the lowest
  number; if there is none, the deletion is refused. Exceptions: if the receiving account already has an
  object of the same name, the old one stays without an owner; folders become "for everyone" as before.
- **Device tokens:** signed in with a device token, the profile no longer shows an API token, and you can
  neither create an API token nor change your own password with it. Sign in with the password for that.
- **Managing users without superuser rights:** you can only give an account groups you are in yourself and
  permissions you hold yourself.
- **Two-factor sign-in:** TOTP keys shorter than 16 characters (Base32) no longer count as a second factor.
  The usual authenticator apps are not affected.
- **Remote-user header:** if only the switch for the web UI is on (`PAPERRUST_ENABLE_HTTP_REMOTE_USER`), the
  header is no longer evaluated on paths containing `/api/`, as in paperless-ngx. The API needs
  `PAPERRUST_ENABLE_HTTP_REMOTE_USER_API`.
- **Consuming, tags from barcodes:** a document with an owner now only gets the owner's own tag or a tag
  without an owner, never another user's private tag of the same name. For documents without an owner nothing
  changes; `PAPERRUST_CONSUMER_UNOWNED_PUBLIC_ONLY` makes that stricter.

**Command line and desktop**

- **`manage settings`:** secret input comes from a file or the environment instead of the command line:
  `--passphrase-file`, `--old-secret-key-file`, `set KEY --value-file` (`-` = standard input),
  `PAPERRUST_SETTINGS_PASSPHRASE`, `PAPERRUST_OLD_SECRET_KEY`. The old options still work, with a warning.
  `export --format env` together with a passphrase is refused (that format cannot be encrypted). An import
  requires a file in this version's format (`version: 1`).
- **`document_exporter --delete`:** is refused when the target is a PaperRust folder or contains one
  (originals, archive, thumbnails, consumption folder, search index, trash, data or media folder).
- **Desktop app:** "Take over an existing database" is refused when the local database already has content;
  before replacing, a backup is always written to `backups/…-vor-datenbank-umzug`. The Windows installer does
  not install into a folder that already contains foreign subfolders named `light`, `static`, `pgsql`,
  `tesseract`, `pdfium` or `fonts`. The offline copy of a server profile is loaded again once at the next
  sign-in if it is not yet bound to an account.

**For programs that use the API**

- **Workflows:** The passwords of an action and the values of webhook headers are returned as `**********`
  in every answer, no longer in clear text. Sending the mask back unchanged keeps the stored value; a mask
  that cannot be matched to a stored value gives 400. The address, parameters and body of a webhook are not
  masked.
- Files that are not PDF are served with the header `Content-Security-Policy: sandbox`.
- `POST /api/documents/selection_data/` answers 400 for foreign as well as missing documents (before: 403
  for foreign ones).
- In API v2, `document_count` is `null` without the "view documents" permission.

## Known limits

As in [0.1.2](RELEASE-NOTES-0.1.2.en.md#known-limits). Work outside page OCR (PDF/A, thumbnails, text extraction)
does not count towards the shared pool yet.

## Updating

- Servers without Docker (Linux package, `tar.gz`): run `paperrust manage migrate` once after updating.
  Docker, the desktop app and the FreeBSD service do this themselves at start.
- Docker: set the image to `ghcr.io/paperrust/paperrust:0.1.3` and restart.
- Desktop/Linux package: install the new package. As always, back up first.
