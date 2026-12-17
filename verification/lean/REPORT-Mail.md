# Report: pl-mail (Lean 4)

File `PaperRustProof/Mail.lean`, namespace `PaperRustProof.Mail`. Check:
`lake env lean PaperRustProof/Mail.lean` – no errors, no warnings, no `sorry`, no own axioms.
15 main theorems, 1 finding theorem.

## What is modelled (`crates/pl-mail/src`)

`fetch/criteria.rs`: `fnmatch` (`*`, `?`, literals), inclusion/exclusion match; `fetch/client.rs`:
`plan_batches`; `fetch/handler.rs`: the dedupe loop of `handle_mail_rule` with the reservation; `fetch/db.rs`:
the UIDVALIDITY condition of `processed_uids`, `finalize_processed`; `fetch/tasks.rs`: `record`, `retry_delay`,
`moved_target`, `changed_action`, `uidvalidity_mismatch`; `oauth.rs`: `decide`, `expiration_after` (old and new);
`accounts.rs`: the password field of `represent`, the password choice and `needs_refresh` of the connection test.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| M1 | `fnm_literal`, `fnm_star_suffix` | A pattern without wildcards matches only itself; `*text` matches exactly names ending in the text; `*` matches all. |
| M2 | `attachment_filter_spec` | No filters: everything is taken. Otherwise an attachment must match a non-empty inclusion pattern and no non-empty exclusion pattern. |
| M3 | `plan_batches_partition` | Batches in order are exactly the mails not over the per-mail limit; the oversized list is exactly the rest. |
| M4 | `plan_batches_bounded` | No empty batch; each batch is a single mail or within the byte budget; saturation cannot hide an overrun. |
| M5 | `consumed_once_per_run` | In one run no mail is queued twice, none that already has a processed row for the rule, and every queued mail has its reservation. |
| M6 | `not_consumed_again` | A mail queued in one run is not queued for that rule again in a later run. |
| M7 | `validity_spec` | A row with the same UIDVALIDITY is found again; a row with another one is not. |
| M8 | `record_spec` | After recording, the row is final; a second report changes nothing; an already-final row keeps its status. |
| M9 | `retry_spec` | Retry only for transient errors and counter 0, 1, 2, with delays 120 / 900 / 3600 s; otherwise the task ends. |
| M10 | `action_guard` | The mail action runs only if account, folder, action (and move target / tag) and UIDVALIDITY recorded at import still hold. |
| M11 | `oauth_decide_spec` | The stored token is used exactly when it is valid in the future; the provider is asked only if type and refresh token are unchanged and the token is expired. |
| M12 | `expiry_total` | Fixed code: never a panic; a stored expiry is exactly now + expires_in and representable; otherwise an error. |
| M13 | `represent_hides_secrets` | The account representation does not depend on password or refresh token (true by construction of the model). |
| M14 | `stored_secret_only_same_target` | In the connection test the stored password and refresh token are used only for the stored target; `****` with another target gives 400. |

## Findings

**M-1 (fixed)** – `oauth.rs` (`refresh_account_oauth_token`, line 183) and `oauth_callback.rs` (line 209):
`Utc::now() + Duration::seconds(expires_in)` panics in chrono when the provider-supplied `i64` is out of range
(e.g. `"expires_in": 9223372036854775807`). That hit the mail worker and the callback request handler. Fix:
`oauth::expiration_after(now, expires_in)` with `Duration::try_seconds` and `checked_add_signed`; `None` gives a
500 answer in both places and nothing is stored. Lean: `Finding.huge_expires_in_panics`. Test
`expiry_from_the_provider_cannot_panic` (not run yet). Contract `docs/contract/pl-mail.md` updated.

## Assumptions

Patterns are pre-tokenised (a `*` run is one token), lower case; a mail is (uid, size), the budget is below
`u64::MAX`; one model uid stands for (folder, uid); whether a mail yields consume tasks is an arbitrary function;
the stored UIDVALIDITY text equals the number it denotes; chrono limits are parameters.

## Not covered

Character classes `[seq]` / `[!seq]` of `fnmatch`; the IMAP search string (`make_criterias`) and the age cutoff;
MIME parsing; the temporary attachment file name (`pl_templating::sanitize_filename` can yield `.` / `..`, which
only makes the file creation fail for that mail); concurrency of two workers on one account; deletion of the
reservation when enqueueing fails; `is_transient`; the full field list of `represent`; `stored_target_matches`.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
