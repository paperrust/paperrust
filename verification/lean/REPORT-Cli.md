# Report: pl-cli (Lean 4)

File `PaperRustProof/Cli.lean`, namespace `PaperRustProof.Cli`. Check:
`lake env lean PaperRustProof/Cli.lean` – no errors, no warnings, no `sorry`, no own axioms.
8 main theorem groups (X1–X8) plus findings and sharpness theorems.

## What is modelled (`crates/pl-cli/src`)

- `export/exporter.rs`: the `generate_base_name` loop with the new `document_arcs` and `claim_names`.
- `export/safepath.rs`: `is_safe_relative`, `has_drive`, join/resolve.
- `export/zip.rs`: `sanitize_member`, `extract_filtered`; from `open`, the end-record search, the entry loop with
  `MAX_ENTRIES` and the ZIP64 extra field; `finish`; the ZIP64 check in `write_stream`.
- `users.rs`: `createsuperuser` (`--no-input` and the interactive password loop), `admin_password`,
  `manage_superuser`, `changepassword`; `fuzzy.rs`: the delete confirmation.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| X1 | `export_names_distinct`, `fixed_case`, `no_collision_same_choice` | No two exported files ever get the same archive name (originals, thumbnails, archive versions, across all documents). Without a collision, the counter chosen is exactly upstream's. |
| X2 | `safe_path_stays_inside`, `unsafe_paths_escape` | A manifest path that passes `is_safe_relative` stays under the target root and adds only plain names. `../x` and `/etc/x` would escape without the check. |
| X3 | `zip_member_stays_inside` | Every component `sanitize_member` adds is a plain name, never empty, `.` or `..`, on Unix and Windows. |
| X4 | `unzip_within_limit` | Bytes written to disk never exceed the unzip limit, for any zip bomb or lying size field, also when the import stops halfway. On success every entry has exactly its declared size. |
| X5 | `entries_bounded`, `eocd_reads_in_bounds` | At most `MAX_ENTRIES` entries are read, each ≥ 46 bytes inside the central directory. The end-record reads stay in bounds. |
| X6 | `zip64_round_trip` | The reader recovers exactly the file size, compressed size and offset the writer stored, for every value, with or without ZIP64. |
| X7 | `no_blank_superuser_password` | No user command stores a usable blank password. The interactive loop requires two equal entries that are not blank and either valid or explicitly bypassed. `manage_superuser` creates only when the name is free and no superuser exists. `changepassword` stores only an equal, validated pair within 3 attempts. |
| X8 | `fuzzy_delete_needs_confirmation` | Deletion happens only with `--delete` and either `--yes` or a typed y/yes. Just Enter deletes nothing. |

Also proved: `local_header_exact` (a non-ZIP64 local header never holds a truncated size).

## Findings (fixed; the new tests have not been run)

- **CLI-1** `users.rs`, `createsuperuser --no-input` (about line 246): an empty or blank
  `DJANGO_SUPERUSER_PASSWORD` became a usable empty password, which the login accepts (e.g. HTTP Basic `admin:`).
  Reachable through a template that ships the variable empty. Django behaves the same. Fix: reuse
  `admin_password()`: empty or blank now means an unusable password. Lean: `Finding.old_empty_password_usable`.
  Test `noinput_blank_password_is_not_used`. Deliberate deviation from Django, noted in the contract.
- **CLI-2** `export/exporter.rs`, base-name loop (about lines 1112-1150; upstream has the same gap): uniqueness
  was checked only on the stem. Without `--use-folder-prefix`, the original of a document titled "x-archive"
  (PDF) and the archive version of a document titled "x" both got `x-archive.pdf` (same for a `.webp` original
  vs a thumbnail). In a directory export the second file overwrote the first; either way one document was
  restored with the wrong file. Fix: `document_arcs` and `claim_names`: a counter is taken only if none of the
  document's three names is already used. Nothing changes without a collision. Lean:
  `Finding.old_names_collide`. Test `archive_names_never_collide`.
- **AUD-1e (from the attack-pattern audit)** `export/zip.rs`: the ZIP import had no entry-count cap. Now
  `MAX_ENTRIES = 1_000_000`, checked against the declared count and the entries actually found, before anything
  is unpacked. Test `entry_count_capped`.

Contract `docs/contract/pl-cli.md` updated.

## Assumptions

Paths are lists of parts split at `/` and `\`; a leading separator or a drive replaces the root; symlinks are not
modelled (the code also canonicalizes); the counter loop is modelled with a step budget; the decoder is given by
the sizes of the pieces it produces, CRC is not modelled.

## Not covered

Manifest round trip and the importer's database part; version checks (upstream only warns); link checks
(`arc_target_nolink`/`source_in`); `recover_publication`. Risk notes, not fixed: LZMA dictionary memory (`xz2`
with memlimit `u64::MAX`, dictionary size comes from the archive; Python behaves the same). Windows only,
unverified: a member part like `".. "` passes the `..` check because the trim removes only dots.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
