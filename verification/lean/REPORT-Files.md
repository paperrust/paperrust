# Report: pl-files (Lean 4)

File `PaperRustProof/Files.lean`, namespace `PaperRustProof.Files`. Check:
`lake env lean PaperRustProof/Files.lean` – no errors, no warnings, no `sorry`, no own axioms.
13 main theorems, 2 finding theorems. Note: `pl-files` has no HTTP `Range` handling (files are always sent
whole); the byte cutter of the ZIP writer (`SkipRange`) is proved instead.

## What is modelled (`crates/pl-files/src`)

`files.rs` (`guarded_conditional_view`), `conditional.rs` (`evaluate`, `finish`), `share.rs` (`inner`,
`creator_may_share`, `bundle_absolute_path` before/after), `naming.rs` (quoted `filename=`, ASCII fallback,
`url_quote`, `truncate_utf8`, `public_filename` before sanitising), `bulk.rs` (`UniqueNames::unique`, `plan`,
size budget), `zipw.rs` (32-bit/ZIP64 choice, local header check, `SkipRange::write`).

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| F1 | `refusal_reveals_nothing` | If the permission check fails, the answer is exactly the refusal: no file bytes, no `ETag`/`Last-Modified`, no 304/412. File bytes only when authorized and the precondition says proceed. |
| F2 | `evaluate_spec` | No conditional headers → view runs. 304 only for GET/HEAD. `If-Modified-Since` ignored when `If-None-Match` is present; `If-Unmodified-Since` ignored when `If-Match` is present. A weak or missing ETag never satisfies an `If-Match` list. A matching `If-None-Match` gives 304. |
| F3 | `share_link_gate` | A share link gives file content only while it exists, is not expired, and its creator still exists, holds the view permission and may see the document(s). A bundle additionally must be ready with an accepted path. |
| F4 | `accepted_name_stays_in_bundle_dir` | After the fix, every accepted name opens below the bundle directory, whether or not the target exists. |
| F5 | `quoted_filename_round_trip` | A file name cannot break out of `filename="…"`: a reader gets back exactly the name and the header continues where the code closed the quote. |
| F6 | `fallback_has_no_quote` | The ASCII fallback name has no `"`, `\` or `,`. |
| F7 | `url_quote_exact` | `filename*=` decodes back to exactly the bytes. Literal bytes are only letters, digits, `_ . - ~ /`; everything else is `%XX`. |
| F8 | `public_name_length` | A ZIP/download name has at most 255 bytes before sanitising. Only the document part is cut, never the counter or extension, and no character is split. |
| F9 | `memo_changes_nothing` | The remembered start counter returns the same counter as a search from 0; it is free and the invariant holds afterwards. |
| F10 | `archive_names_distinct` | Entry names of one archive are pairwise different and repeat no earlier name. |
| F11 | `zip_numbers_exact` | No size, offset or count is cut by a cast. More than 65535 entries always get the ZIP64 end record. |
| F12 | `budget_respected` | With a size limit, a built archive never exceeds it; the sum cannot wrap. |
| F13 | `skip_range_exact` | However the output is split into buffers, exactly the bytes `lo ≤ offset < hi` are removed. |

## Findings

**F-1 (fixed)** – `share.rs:155` `bundle_absolute_path`. `config::resolve` canonicalizes only if it can; otherwise
it keeps `dir/<name>` unchanged. The check after it is `Path::starts_with`, which compares components and does
not interpret `..`. So when the target could not be canonicalized (missing file, or a volume where canonicalize
fails), every relative name passed, including `../x`. Severity low: `file_path` comes from the database (written
by the bundle builder, also by the importer). Fix: before resolving, refuse any name with a component other than
a plain name or `.`. A name like `sub/../a.zip` now gives 503 (the builder never writes such names). Lean:
`Finding.old_check_accepts_everything`, `Finding.old_check_leaves_bundle_dir`. Test
`share::tests::bundle_path_stays_in_bundle_dir` (not run yet). Contract: `docs/contract/pl-files.md`, Known
differences item 1.

Observations, not changed: the reserved-name branch of `sanitize_filename` (`CON` → `CON_`) appends after
truncation, so a name can exceed 255 bytes by a few (as upstream pathvalidate); the `UniqueNames` loop has no
attempt bound (unlike pl-templating's 1,000,000).

## Assumptions

`authorize` and `view` are given by their result; ETag = (weak, value); the quoted-string reader follows RFC
9110; names are compared after `name_taken`'s normalisation; paths are component lists, symbolic links are not
modelled; F12 assumes the limit is below `u64::MAX`.

## Not covered

`sanitize_filename` applied to the public name (same rules as Templating T1); termination of the `UniqueNames`
loop; ZIP byte layout and compression, header parsing, MIME, thumbnails, `db.rs` SQL, `resolve.rs`; symlink
escapes (handled by canonicalize when the target exists).

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
