# Report: pl-server (Lean 4)

File `PaperRustProof/Server.lean`, namespace `PaperRustProof.Server`. Check:
`lake env lean PaperRustProof/Server.lean` – no errors, no warnings, no `sorry`, no own axioms.
7 main theorems.

## What is modelled (`crates/pl-server/src`)

| Rust | Model |
|---|---|
| `routing.rs`: `plan_with`, dispatch of `build_router` | routes with abstract id / method / normalised path / spelling; the router picks among active routes with an arbitrary matcher |
| `body.rs`: `buffer_with` (size decisions) | list of frame sizes |
| `frontline.rs`: `log_path` | first segment after each secret prefix |
| `django_mw.rs`: `set_default`, `security_headers`, `finish_headers` | header map as a function; the middle steps are an arbitrary function |
| `ws.rs`: `status_socket`, `Live::still_valid`, `restrict_deleted` | look-ups are inputs |
| `serve.rs`: `max_connections` | optional natural |

## Theorems

| # | Name | Plain words |
|---|---|---|
| 1 | `plan_spec` | A route is mounted exactly when `routes.toml` does not say `off`; no mounted route shares id or method-and-path with an off route; ids and method-and-path pairs are unique; every key in `routes.toml` names a real route (a misspelt id stops the start) unless its module is not in the build. |
| 2 | `off_route_never_served` | Whatever the request and the matching, the handler that runs belongs to a route that is not `off`. |
| 3 | `body_bounded` | A body is buffered exactly when its total size is within the limit; otherwise it is refused and never more than the limit was kept. |
| 4 | `logPath_redacts`, `logPath_independent` | A share / password-reset / e-mail-confirmation path is logged as prefix + `<redacted>`; the line is the same for any two secrets. |
| 5 | `security_headers_always` | All three branches of `finish_headers` leave the three security headers present; non-exempt ordinary responses carry `X-Frame-Options`. |
| 6 | `websocket_rules` | A socket opens only for a valid session with allowed `Origin`, or (without session) a valid device token; a foreign `Origin` with a session is refused even with a device token; after the re-check period the socket survives only if the credential still resolves to the same account; deletions are told only for documents this socket has seen. |
| 7 | `maxConnections_bounds` | The connection limit is always between 16 and the semaphore maximum. |

## Findings

None from the proof of this file.

**SV-1 (found through `Consumer.lean` C-1, fixed by the coordinator, no Lean model)** – `upload.rs`: the upload
form accepted `archive_serial_number` up to `0xFFFFFFFF`, which the `integer` column cannot hold. Now
`ASN_MAX_STORABLE` (2147483647); larger values get 400. Test lines added to the `integer_field` unit test (not
run yet). Contract: "Upload: ASN bound" in `docs/contract/pl-server.md`.

Observation, no fix: when a specific route is `off`, a wider active pattern (`{id}`, `{*rest}`) may match the
same URL. The off handler never runs, but the URL may get another handler's answer instead of the plain 404.

## Assumptions

axum serves only mounted routes; at most one secret prefix matches a path; the steps between `X-Frame-Options`
and `security_headers` do not remove `X-Frame-Options`; `Semaphore::MAX_PERMITS ≥ 2048`.

## Not covered

Pattern overlap preference in axum, the spelling rule (modelled, no theorem), 404 text, host validation,
CORS/CSRF, body time-outs, uploads, log rotation, worker start, websocket event visibility, concurrency.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
