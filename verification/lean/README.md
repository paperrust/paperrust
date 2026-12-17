# Formal proofs (Lean 4)

Machine-checked proofs about the pure logic of every backend crate, each on a small model that
follows the Rust code line by line. Lean 4.36.0, no Mathlib, no `sorry`, no own axioms.
The TLA+ models next to this folder (`../folders`, `../parallel-ingest`, `../task-queue`) cover
concurrency; the Lean proofs cover the sequential rules (who may do what, what a function returns
for every input, which bounds always hold).

**Check:** `cd verification/lean && lake build` (needs `elan`; on this machine
`export PATH="$HOME/.elan/bin:$PATH"`). A single file: `lake env lean PaperRustProof/<File>.lean`.

## Conventions for a proof file

- One file per crate: `PaperRustProof/<CrateInCamelCase>.lean`, namespace `PaperRustProof.<Name>`
  (`pl-authz` -> `Authz.lean`, `pl-documents-write` -> `DocumentsWrite.lean`).
  Self-contained: no imports of other proof files, no Mathlib, only Lean core/`Std`.
- Header comment: the Rust files and functions modelled (path and function names), and the
  modelling assumptions (what is simplified, what is taken as given).
- The model follows the code, not the wish: same order of checks, same branches. Where the code
  uses SQL, model the rows as lists and the query as a function; say so.
- Main theorems state a promise a user or operator relies on ("without the permission the request
  never passes", "the result is always within the bounds", "round trip gives the input back").
  Trivial restatements of a definition do not count.
- A defect found while proving goes into `namespace Finding` as a proven counterexample theorem on
  the model of the code **before** the fix; the fixed code gets its own model and the positive
  theorem. Sharpness examples ("the bound is tight") are welcome.
- No `sorry`, no `admit`, no `axiom`, no `native_decide`, no `unsafe`. The file ends with
  `#print axioms` for every main theorem; only `propext`, `Quot.sound`, `Classical.choice` may show.
- The file must compile without errors and without warnings.
- One report per file: `REPORT-<Name>.md` (English): what is modelled, table of theorems in plain
  words, findings (with file:line, how reachable, what was fixed), assumptions, what is not covered,
  the `#print axioms` output.

## State (2026-12-11)

40 files, one per backend crate (`pl-envlive` is part of `Core.lean`), about 29900 lines and
1096 theorems. `lake build`: no errors, no warnings; all theorems rest only on `propext`,
`Quot.sound`, `Classical.choice`.

| Crate | File | Main promise proved | Defects found (all fixed unless noted) |
|---|---|---|---|
| pl-accounts | `Accounts.lean` | login, reset and MFA flows only pass with the right proof | – |
| pl-ai | `Ai.lean` | chat and semantic search never show a passage from a document the user may not see | AI-1 parameter limit |
| pl-api-v2 | `ApiV2.lean` | device tokens and v2 routes only pass with rights | – |
| pl-auth-api | `AuthApi.lean` | nobody grants rights they do not hold | B1 staff flag, B2 permission delegation |
| pl-authz | `Authz.lean` | without the permission a request never passes | A1, A2 integer edge cases |
| pl-automation | `Automation.lean` | export/import of rules is faithful | A-F1 else-trigger filter |
| pl-classifier | `Classifier.lean` | predictions stay inside the trained labels | – |
| pl-cli | `Cli.lean` | export names never clash, import never leaves its folder or its size limit | CLI-1 blank admin password, CLI-2 name clash |
| pl-consumer | `Consumer.lean` | ASN and duplicate checks before a document is stored | C-1 ASN above int4 |
| pl-core, pl-envlive | `Core.lean` | filters, paging and configuration layers | C1–C4 |
| pl-dbmigrate | `Dbmigrate.lean` | migrations run in order, once | – |
| pl-docfilter | `Docfilter.lean` | filters never widen what a user may see | – |
| pl-documents | `Documents.lean` | list/detail rules, counters | D-1 integer parsing |
| pl-documents-write | `DocumentsWrite.lean` | deletes and edits hit exactly the chosen documents | DW-1 wrapping id |
| pl-domain | `Domain.lean` | value types and round trips | – |
| pl-fields-views | `FieldsViews.lean` | custom fields and saved views validation | two upstream-identical limits, unchanged |
| pl-files | `Files.lean` | served paths stay inside the media folder | F-1 bundle path |
| pl-guard | `Guard.lean` | backups and alarms are not lost | G1–G3 |
| pl-indexer | `Indexer.lean` | index updates cover every change | – |
| pl-labels | `Labels.lean` | label CRUD rules | – |
| pl-mail | `Mail.lean` | mail rules and OAuth expiry | M-1 expiry overflow |
| pl-matching | `Matching.lean` | a workflow runs only when its trigger matches | M-1 date overflow |
| pl-objects | `Objects.lean` | object CRUD and uniqueness | O-F1 rename without owner |
| pl-ocr | `Ocr.lean` | parallel pages give the serial result; render memory is bounded | O-1 page range overflow |
| pl-parsers | `Parsers.lean` | ZIP, XML, mail and text limits always hold | P-1 time zone overflow |
| pl-pdfops | `Pdfops.lean` | split/rotate/delete produce exactly the requested pages | D-1 `/Count` overflow |
| pl-pdftools | `Pdftools.lean` | child process gets no secrets; redaction is safe-sided | T-1 comment only |
| pl-ppocr | `Ppocr.lean` | reading order loses no text line | PP-1 square page refused |
| pl-queue | `Queue.lean` | schedules, back-off, task status | Q-F1–Q-F4 |
| pl-scan | `Scan.lean` | scan jobs stay within limits; cancel never imports | S-1 job lookup by suffix |
| pl-search | `Search.lean` | search results respect visibility | S-1 rank overflow |
| pl-server | `Server.lean` | request admission (session, origin, device) | upload ASN bound |
| pl-settings | `Settings.lean` | setting layers resolve in the documented order | S1 overlay |
| pl-store | `Store.lean` | repository queries | – |
| pl-sync | `Sync.lean` | a client following the feed misses no change | S-1 page cut, S-2 bootstrap cursor (both fixed) |
| pl-sync-client | `SyncClient.lean` | the client converges to the server state | SC-1 restart loop |
| pl-system | `System.lean` | status and task views | – |
| pl-templating | `Templating.lean` | rendered storage paths are safe | – |
| pl-timeline | `Timeline.lean` | timeline ordering | – |
| pl-workflows | `Workflows.lean` | workflow CRUD validation | – |

Details, assumptions and what is not covered: the `REPORT-<Name>.md` next to this file.
A proof holds for the model; that the model matches the Rust code is checked by reading
(each model names its functions), not by the machine.
