# Report: pl-accounts (Lean 4)

File `PaperRustProof/Accounts.lean`, namespace `PaperRustProof.Accounts`. Check:
`lake env lean PaperRustProof/Accounts.lean` – no errors, no warnings, no `sorry`, no own axioms.
9 main theorems, no findings.

## What is modelled (`crates/pl-accounts/src`)

| Rust | Model |
|---|---|
| `ratelimit.rs` `apply_rate`, write rule of `consume` | `prune`, `applyRate`, `stepR` |
| `ratelimit.rs` `client_ip` (no trusted header) | `clientIp` |
| `flow.rs` `perform_login`, `resume_login`, `STAGES` | `performLogin`, `resumeLogin`, `resumeLoop`, `stages` |
| `flow.rs` `peek_login` (timeout), `Login::password_unchanged` | `peekLogin`, `passwordUnchanged` |
| `views.rs` `mfa_view`, `clean_code` | `mfaView`, `cleanCode` |
| `views.rs` `validate_recovery_code` (seed branch), `recovery_state` | `findCode`, `validateRecovery` |
| `reset.rs` `check_token`, `recovery_address_valid` | `checkToken`, `recoveryAddressValid` |
| `flow.rs` `int_to_base36`, `base36_to_int` | `intToBase36`, `base36ToInt` |

## Theorems

| # | Name | Plain words |
|---|---|---|
| 1 | `rate_limit_window` | With requests (real or dry runs) at non-decreasing times, a request is allowed only if fewer than `n` consumed units lie in the last `d` seconds; dry runs consume nothing. |
| 2 | `client_ip_sound` | Without configured proxies the header is ignored; with `count` proxies the entry `count` from the right is used (always inside the list) and entries put in front by the client change nothing; too few entries is an error. |
| 3 | `perform_login_sound` | After a correct password the session is logged in only if the account is active, needs no second factor and waits for no mandatory e-mail confirmation. |
| 4 | `mfa_view_sound` | The code page logs in only with a parked login not older than 900 s, MFA still required, unchanged password, an attempt the failed-login limit let through, a code accepted by one of the account's authenticators, and no open mandatory confirmation. |
| 5 | `password_binding` | A parked login with a binding continues only while the account's session hash is the bound one. |
| 6 | `recovery_code_single_use` | An accepted recovery code is a stored code whose bit was not set; afterwards the bit is set and no later attempt can be accepted through that code. A damaged mask accepts nothing. |
| 7 | `check_token_sound` | A reset token is accepted only in the two-part form, with a readable timestamp, equal to the server's token for that timestamp, at most 259 200 s old. |
| 8 | `base36_round_trip` | The timestamp written into a token is read back unchanged for every time ≥ 0. |
| 9 | `recovery_address_sound` | An address row counts for password recovery only if it is the profile address or the primary row still is; a withdrawn address never counts. |

## Findings

None. No Rust file of this crate was changed.

## Assumptions

- Cache and database as values (history = list, authenticator rows = list, `used_mask` = natural number).
- Time in whole seconds; request times do not go backwards.
- HMAC, TOTP and `compare_user_code` are black boxes; `constant_time_eq` is equality; `mask & (1 << i) != 0` is
  `Nat.testBit mask i`.
- `clean_client_ip` is the identity.
- In `mfaView`, `pending` stands for "a parked login exists, names an account and that account loads".

## Not covered

- `ratelimit::rollback` and `clear` (the window theorem counts consumed units without rollback), several rates
  per action, contention handling in `update_history`.
- `client_ip` with a trusted header; `clean_client_ip`.
- `auth.rs`, `signup.rs`, `emailaddr.rs`, `oauth2.rs`, `oidc.rs`, `social.rs`, `socialaccount.rs`, `page.rs`
  (`url_has_allowed_host_and_scheme`), `mail.rs`, `desktop.rs`.
- `mfa_stage_applies`, the verify-e-mail stage in detail.
- `validate_recovery_code`: the `migrated_codes` branch; row locking against two parallel uses.
- `check_token`: the HMAC value itself, a timestamp in the future (accepted as in Django; needs a valid HMAC).

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
