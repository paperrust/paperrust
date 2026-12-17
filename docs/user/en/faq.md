# Frequently asked questions

[Deutsch](../faq.md) · [Documentation overview](README.md)

<a id="what"></a>

## What is PaperRust – and what is it not?

A document archive that grew out of paperless-ngx v3.4.2, rewritten in Rust: same REST API, same
database, same files – but a single program without Python, Redis, Celery, Tika and Gotenberg. On top
of that it has its own interface (PaperRust design) and its own features such as Automation with a
test run, built-in AI, PDF tools and ransomware protection. The classic interface in the style of
paperless-ngx can still be chosen. PaperRust is an **independent project** and not affiliated with the paperless-ngx team; please do not
report PaperRust bugs to paperless-ngx.

<a id="apps"></a>

## Do my apps and scripts keep working?

Yes, if they use the paperless-ngx REST API: paths, fields, status codes and error texts are the same
(checked with parity tests against Django). Only `/admin/` and the allauth "headless" API are
missing ([list](installation.md#standalone-limits)).

<a id="data"></a>

## Do I have to convert my data?

No. One command (`paperrust migrate --from …`) or the assistant in the desktop app takes over
everything; with PostgreSQL, if you want, directly in the same database (with an automatic backup).
SQLite and MariaDB are copied to PostgreSQL along the way. See
[Switching from paperless-ngx](umstieg.md).

<a id="back"></a>

## Can I go back to paperless-ngx?

Yes, but no longer with the same database: PaperRust adapts the schema after the switch (tags
first). Going back works via the backup from the switch or via an export from PaperRust
(`document_exporter`, paperless-ngx 3.4.2 format) imported into an empty paperless-ngx. See
[Switching → going back](migration.md#back).

<a id="where"></a>

## Where are my documents?

As in paperless-ngx below `PAPERRUST_MEDIA_ROOT` (`documents/originals`, `documents/archive`,
`documents/thumbnails`), named according to `PAPERRUST_FILENAME_FORMAT` or storage paths
([file names](storage-paths.md)). The desktop app keeps everything below `%LOCALAPPDATA%\PaperRust`
(Windows).

<a id="file-types"></a>

## Which file types are supported?

As paperless-ngx: PDF, images (PNG, JPEG, TIFF, GIF, WebP, HEIC/iPhone photos), text, Office (DOCX,
XLSX, PPTX, ODT/ODS/ODP/ODG, RTF and the legacy formats DOC, XLS, PPT), e-mails (EML). Office files and
mails are read **without Tika**; PaperRust renders the PDF version itself (paperless-ngx uses
Gotenberg) with WordCraft in the helper program `paperrust-pdftool` (see
[Office files on ingest](pdf-tools.md#office-beim-einlesen)). Without the helper the original
is stored without PDF version but stays searchable.

<a id="duplicates"></a>

## Are duplicate documents rejected?

As in paperless-ngx 3.x: duplicates are consumed and marked by default; with
`PAPERRUST_CONSUMER_DELETE_DUPLICATES` they are discarded. The document list has a duplicates filter.

<a id="resources"></a>

## How much memory does PaperRust need? Does it run on a Raspberry Pi?

There are two measurements, both in Docker with PostgreSQL 17 and one run each, in which 230
made-up documents (200 text PDFs, 30 scans) were consumed. The table shows idle memory, PaperRust +
database:

| Device | Date, state | freshly started | after 230 documents |
|---|---|---:|---:|
| small ARM computer, 6 cores (4 for the containers), 8 GB RAM, NVMe | 20 Nov 2026, commit `e546b8f` | 74 + 64 = 138 MiB | 420 + 74 = 494 MiB |
| Raspberry Pi 5, 8 GB RAM, microSD (3 cores for the containers) | 22 Nov 2026, version 0.1.1 | 51 + 72 = 123 MiB | 306 + 81 = 387 MiB |

While documents are being consumed, PaperRust needs more than when idle. The database needs more
memory and disk space with PaperRust than with paperless-ngx. So a **Raspberry Pi 5** has been
measured (on the microSD card the interface answered more slowly at times during a batch import). A
**Raspberry Pi 4** has **not been measured**; with a 64-bit system it should work (same
architecture), but that is not confirmed. The reports (in German) are in the repository at
`results/benchmark/2026-11-20-arm64/bericht.md` and `results/benchmark/2026-11-22-pi5/bericht.md`;
older numbers and conditions: [release notes → performance](../../RELEASE-NOTES-0.1.0.en.md#performance).

<a id="ai"></a>

## Does PaperRust use AI, and is my data private?

AI is off by default. When enabled, document content is sent to the configured model – with a local
model (Ollama) it stays on your machine. See [AI](ai.md).

<a id="broker"></a>

## Do I need Redis/Valkey?

No. Queue, scheduler and status messages run over PostgreSQL. When switching from paperless-ngx,
the Redis/Valkey service (and `PAPERLESS_REDIS`) can be removed afterwards. For several processes (a
separate worker) there is a shared cache in PostgreSQL: `PAPERRUST_CACHE=postgres`.

<a id="docker"></a>

## Is there a Docker image?

Yes: `ghcr.io/paperrust/paperrust` for amd64 and arm64; the tag is the version (e.g. `0.1.3`). You
can also build it yourself from the repository (`docker/Dockerfile`). See
[Installation → Docker](installation.md#docker).

<a id="why-rust"></a>

## Why is it faster?

A compiled program with an asynchronous web server instead of a Python interpreter, plus queries
without N+1 (the document list needs a fixed number of database queries per page, no matter how many
documents). Measurements and their limits:
[release notes → performance](../../RELEASE-NOTES-0.1.0.en.md#performance).
