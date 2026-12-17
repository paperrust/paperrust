# Report: pl-templating (Lean 4)

File `PaperRustProof/Templating.lean`, namespace `PaperRustProof.Templating`. Check:
`lake env lean PaperRustProof/Templating.lean` – no errors, no warnings, no `sorry`, no own axioms.
9 main theorems, no findings.

## What is modelled (`crates/pl-templating/src`)

`pathvalidate.rs` (`is_invalid_char`, `sanitize_filename`), `filepath.rs` (`is_safe_relative_path`),
`file_handling.rs` (`format_filename` with `-none-` removal and second check, suffixes of `generate_filename`,
loop of `generate_unique_filename`, `delete_empty_directories`), `strftime.rs` (week number, UTC offset split).

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| T1 | `sanitized_has_no_separator` | A sanitised value never contains `/`, `\`, `:`, `*`, `?`, `"`, `<`, `>`, `|`, control characters or NUL, on all branches. A title or tag cannot add a directory level. |
| T2 | `dotdot_survives_sanitising` | Sharpness: `..` and ` ..` come back as `..`. The sanitiser alone does not keep a path below the media root. |
| T3 | `safe_path_stays_below_root` | A path that passes `is_safe_relative_path` opens below the media root for every root. Counterexamples show `..`, an absolute value and a backslash are each refused and why. |
| T4 | `format_result_is_safe` | Every path `format_filename` returns passed the check in its final form. The second check is needed: `.-none-./x` is harmless, but removing `-none-` gives `../x`. |
| T5 | `suffix_keeps_component` | The suffixes (`_vN`, `_NN`, file type) never turn the last component into `.`, `..` or nothing and add no directory level. |
| T6 | `unique_name_is_free` | The returned counter names a free path or the document's own. Every smaller counter was taken by another file. It never exceeds the attempt limit. |
| T7 | `unique_name_terminates` | The loop ends after at most `max + 1` probes, however many files exist. |
| T8 | `only_empty_dirs_below_root` | Cleanup removes only empty directories strictly below the root; the root is never removed and nothing outside it is touched. |
| T9 | `strftime_numbers` | Week number is 0..53. A UTC offset is split into h/m/s without loss, m and s below 60. |

## Assumptions

`truncate_bytes` returns some prefix; the reserved-name branch only inserts `_`; whitespace is ASCII; join is
like `Path::join` (an absolute value replaces the root); no symlinks; the file system does not change during the
unique-name loop.

## Not covered

The template engine (minijinja) and its filters; `clean_filepath`, `windows_safe_parts`, the 32 KiB limit,
`convert.rs`; the archive shortcut of `generate_unique_filename`; the 255-byte bound of the sanitiser (Files F8);
races with other writers (TOCTOU between "free" and "create"); other `strftime` directives.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
