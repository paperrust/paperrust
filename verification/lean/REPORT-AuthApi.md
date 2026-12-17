# Report: pl-auth-api (Lean 4)

File `PaperRustProof/AuthApi.lean`, namespace `PaperRustProof.AuthApi`. Check:
`lake env lean PaperRustProof/AuthApi.lean` – no errors, no warnings, no `sorry`, no own axioms.
9 main theorems, 2 finding theorems.

## What is modelled (`crates/pl-auth-api/src`)

| Rust | Model |
|---|---|
| `totp.rs` `validate_totp_code_at`, `compare_user_code` | `validateTotpAt`, `compareUserCode` |
| `token.rs` `mark_code_used` (cache `add`, 30 s) | `cacheAdd` |
| `token.rs` `obtain_token_inner` | `obtainToken` |
| `throttle.rs` `decide` | `prune`, `allow`, `stepT` |
| `http.rs` `get_value` (boolean field) + `validate_user` loop, `users.rs` `requested_bool` | `validatedBool`, `requestedBool` |
| `users.rs` `update_guard`, `effective_flags`, flag part of `update_impl` and `create` | `updateGuard`, `effective`, `updateFlags`, `createFlags` |
| `users.rs` `groups_delegable`, `check_delegation` | `groupsDelegable`, `permsDelegable`, `checkDelegation` |
| `groups.rs` `permissions_delegable`, `check_permission_delegation`, permission part of `create`/`update_impl` | `groupUpdate` |

## Theorems

| # | Name | Plain words |
|---|---|---|
| 1 | `totp_window` | A TOTP code is accepted only if the secret is usable and the code equals the code of exactly the current 30-second step; no tolerance, an empty code never matches. |
| 2 | `totp_code_single_use` | Once a code is marked as used, a second use at any time of the same 30-second step finds the lock still set. |
| 3 | `token_sound` | `/api/token/` hands out a token only for a POST that passed both throttles, with correct credentials for that account and, with MFA, a non-empty, valid, not yet used code. |
| 4 | `throttled_before_password` | A request over a limit is answered without regard to the password result. |
| 5 | `sliding_window` | With requests at non-decreasing times, never more than `n` accepted requests in any window of `d` seconds. |
| 6 | `update_flags_sound` | Whatever a non-superuser sends to `PUT/PATCH /api/users/{id}/` (JSON or form, full or partial, fields present, missing or malformed): an accepted update never touches a superuser and leaves superuser and staff flag unchanged. |
| 7 | `create_flags_sound` | An account created by a non-superuser is never superuser and never staff. |
| 8 | `delegation_sound` | After an accepted account update by a non-superuser, every group of the target was already there or is one of the actor's, every direct permission was already there or is held by the actor. |
| 9 | `group_update_sound` | The same for groups: every permission of the group was already there or is held by the actor; an actor who is a member gains nothing. |

## Findings (both fixed; the new tests have not been run)

- **B1 – staff flag removed through a form PUT** – `users.rs:611` (`update_impl`). A form-encoded
  `PUT /api/users/{id}/` without `is_staff` validates the field to `false` (`http.rs` `get_value`), while the
  guard saw "not provided". A non-superuser with `auth.change_user` could so take the staff flag from any
  non-superuser account. upstream has the same gap. Fix: the guard under the row lock decides on
  `effective_flags(requested, validated)` (line 414), the value that will be written. JSON and PATCH unchanged;
  such a form PUT now gets 403. Lean: `Finding.staff_flag_removed_by_form_put`. Test
  `users::tests::omitted_form_flag_cannot_remove_staff`. Contract: `users.update`, Known differences 28.
- **B2 – no delegation boundary for group permissions** – `groups.rs:247` (`create`) and `:282` (`update_impl`).
  Only the model permission was checked, so an account with `auth.change_group` could add any permission to a
  group it is a member of and so to itself (listed as open under Known differences 30). Fix:
  `check_permission_delegation` (line 213) in the write transaction, for updates under the group row lock: a
  non-superuser may add only permissions it holds; 403 `You can only grant permissions you have yourself`. Lean:
  `Finding.group_permission_escalation`. Test `groups::tests::group_permission_delegation_boundary` (pure part;
  the SQL of the check is compiled only). Contract: Known differences 30.

Both fixes make PaperRust stricter than paperless-ngx (403 where upstream accepts).

## Assumptions

- SQL as lists; a permission is identified with its name; m2m `.set()` replaces the list.
- `hotp_value`, the code format, `normalize_user_code` and the ASCII test are black boxes.
- Time in whole seconds, request times do not go backwards; one cache entry with its creation time.
- `authenticate_credentials_from` (pl-authz) is a black box.

## Not covered

- `profile.rs`, `password.rs`, `ui_settings.rs`, `social.rs`, `qr.rs`, `db.rs`, `fields.rs`, `session.rs`.
- `users.destroy` (heir logic), `deactivate_totp`, the early pre-lock guard of `update_impl`.
- `is_active` on a form PUT without the field (validates to `false` as in upstream; not guarded).
- Base32 decoding, HMAC, `unused_recovery_codes`, `allow_cached`, wait-time computation.
- The SQL of `check_delegation` / `check_permission_delegation` against a real database.
- Concurrency between two writers (row locks are not modelled).

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
