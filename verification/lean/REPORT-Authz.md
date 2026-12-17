# Report: pl-authz (Lean 4)

File `PaperRustProof/Authz.lean`, namespace `PaperRustProof.Authz`. Check:
`lake env lean PaperRustProof/Authz.lean` – no errors, no warnings, no `sorry`, no own axioms.
17 main theorems, 2 finding theorems.

## What is modelled (`crates/pl-authz/src`)

| Rust | Model |
|---|---|
| `user.rs` `User::has_perm` | `User.hasPerm` |
| `perms.rs` `paperless_object_action`, `require_model_perms`, `guardian_has_perm_on` (decision), `check_object_perms_in` | `objectAction`, `requireModelPerms`, `guardianHasPerm`, `checkObjectPerms`, `detailGate` |
| `authn.rs` `AuthContext::deny`, order of the authenticators in `authenticate_with` | `deny`, `authenticate`, `sessionStep`, `basicStep` |
| `objects.rs` `owner_and_key`, `permitted_object_ids` | `authOwner`, `authKey`, `permitted` |
| `owned.rs` `user_can_change`, `check_owner_update` | `userCanChange`, `checkOwnerUpdate` |
| `csrf.rs` `enforce_csrf_with_form`, `check_token_format`, `unmask_cipher_token`, `mask_with`, `does_token_match` | `enforceCsrf`, `formatOk`, `unmask`, `maskWith`, `doesTokenMatch` |
| `basic_throttle.rs` `Counters::reserve`, `release`, `add` | `reserveKind`, `reserve`, `stepEv` |
| `clientip.rs` `throttle_client_ip` | `throttleClientIp` |
| `hashers.rs` `verify_password` (PBKDF2 branch, amount of work) | `pbkdf2Work` |
| `signing.rs` `b62_encode`, digit loop of `b62_decode` | `b62Encode`, `encDigits`, `decMsb` |
| `session.rs` `add_oauth_state` | `keepState`, `addOauthState` |

## Theorems

| # | Name | Plain words |
|---|---|---|
| 1 | `model_perms_sound` | A request passes `require_model_perms` only for an authenticated, active user and a mapped method, and only as superuser or with exactly the model permission of that method. |
| 2 | `object_gate_sound` | An owned object passes the object check only for its owner, an active superuser, or an active user with a grant for the action of the method. |
| 3 | `forbidden_only_with_view` | 403 is answered only to users who may already view the object and only for write methods; everybody else gets the same 404 as for a missing object. |
| 4 | `detail_gate_sound` | Both checks together: model permission of the method and (unowned, owner, superuser or grant for the same action). |
| 5 | `permitted_sound` | A row is listed only if unowned, owned by the user, granted, or the user is an active superuser; anonymous sees unowned rows only, inactive accounts nothing. |
| 6 | `list_matches_detail` (+ `anonymous_sees_only_unowned`, `version_follows_root`) | For an active user a row is listed exactly when a GET on it passes the object check. A version row is decided by the owner of its root document. |
| 7 | `user_can_change_sound` | `user_can_change` is true only for unowned objects, the owner, an active superuser or a holder of a change grant (direct or by group). |
| 8 | `owner_update_sound` | Who is neither superuser nor owner of an owned object can neither change its owner nor send `set_permissions`. |
| 9 | `csrf_sound` | A state-changing request passes only with a verified Origin (if sent), a well-formed CSRF cookie and a well-formed token (form field for POST, else header) that matches the cookie's secret. |
| 10 | `csrf_order` | Safe methods pass unchecked; a bad Origin rejects whatever the token says; a missing cookie rejects whatever token is sent. |
| 11 | `unmask_mask` | `unmask_cipher_token` undoes `mask_with` for every 32-character secret and mask; a freshly masked token matches its secret. |
| 12 | `authentication_order` | A session login passed CSRF; a session of an active user with a failed CSRF check is rejected (not anonymous, no later authenticator); Basic succeeds only with a reserved throttle slot, an active account and no MFA. |
| 13 | `throttle_bound` (+ `reserve_sound`) | After any sequence of logins, results and expiries: counted failures + running password checks ≤ 5 per user name and ≤ 10 per address. Parallel requests cannot test more passwords than the limit. |
| 14 | `client_ip_not_forgeable` | With an untrusted peer the throttle address is the peer; behind a trusted proxy, header entries put in front by the client do not change the address. |
| 15 | `pbkdf2_work_bounded` | One password check runs at most 10 000 000 PBKDF2 iterations, and at most 1 000 000 for hashes at or below the standard count. |
| 16 | `b62_round_trip` | The fixed `b62_encode` writes digits that decode to the number, for every integer including the smallest i64. |
| 17 | `oauth_states_bounded` | After `add_oauth_state` at most 5 states are stored and each is the new one or 0–600 s old, computed without overflow. |

## Findings (both fixed; the new tests have not been run)

- **A1** `signing.rs:84` `b62_encode` used `n.abs()`: for `i64::MIN` that panics with overflow checks, otherwise
  the result is `"-"` (decodes to 0). Low reachability: the only caller (`dumps_at`) passes the current time.
  Fix: `n.unsigned_abs()`. Lean: `Finding.b62_encode_old_loses_min`. Test
  `signing::tests::b62_encode_of_smallest_i64`.
- **A2** `session.rs:40` `add_oauth_state` computed `now_unix - *c` unchecked: a stored time near `i64::MIN`
  panics or counts as fresh. Low reachability: the times come from the signed session. Fix: `checked_sub` with
  range `0..=600`. Lean: `Finding.oauth_state_old_keeps_ancient`. Test
  `session::tests::far_past_state_is_dropped`. Contract `docs/contract/pl-authz.md`, Known differences 23.

## Assumptions

- SQL as functions/lists: a grant lookup is a Boolean, the `WHERE` clause of `permitted_object_ids` a predicate
  on one row, the join to the root document a function.
- Ids are natural numbers; i64 wrap-around is modelled only for the two findings.
- CSRF characters are indices in `CSRF_ALLOWED_CHARS`; `constant_time_eq` is equality; `origin_verified` and
  `check_referer` are inputs.
- The authenticators other than session and Basic are abstract steps (skip / error / user).
- The Basic throttle is modelled for one (address, user name) pair; expiry is an event.

## Not covered

- The SQL text itself (joins, `paperrust_grant` index, soft-delete filter), `set_permissions_for_objects`,
  `validate_ids`, `parse_set_permissions`, `permitted_objects_filter`, `restrict_to_*`.
- `origin_verified`, `check_referer`, `is_same_domain`, `get_host`, cookie parsing, the form-token middleware.
- Remote-user, token and device-token authenticators in detail; `session_user`; the debug authenticator.
- Argon2 / bcrypt / scrypt parameter limits, PBKDF2 itself, HMAC signing, `decode_session`.
- The shared (cache-backed) throttle store and several addresses/users at once.
- `add_oauth_state`: the stable sort and that the new state survives the cut to 5.
- `throttle_client_ip`: parsing of the header, IPv4-mapped addresses, CIDR matching.
- Timing behaviour of comparisons.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`; both findings on none.
