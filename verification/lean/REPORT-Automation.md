# Report: pl-automation (Lean 4)

File `PaperRustProof/Automation.lean`, namespace `PaperRustProof.Automation`. Check:
`lake env lean PaperRustProof/Automation.lean` – no errors, no warnings, no `sorry`, no own axioms.

## What is modelled (`crates/pl-automation/src`)

`dryrun.rs` `apply_gate`, `apply_mode`, `pick_trigger`, dry-run limits; `runs.rs` `list` (cursor,
`LIMIT limit+1`, `may_filter_by_document`), `document_ref`; `export.rs` `invert_trigger`, `bare_trigger`;
`mailflow.rs` `bind_to_rule`; `suggest.rs` `cache_put`.

## Theorems

| Theorem | Plain words |
|---|---|
| `apply_gate_spec` | "Apply workflow" is queued exactly when the user owns all chosen documents (or is superuser), the workflow is enabled, and the trigger is "Manual" or the user has `change_workflow`. |
| `unfiltered_run_needs_change_workflow` | The only mode that runs actions without re-checking filters (ingestion trigger) never passes without `change_workflow`. |
| `pick_trigger_spec` | The trigger type used is one the workflow has; ingestion is the default only if nothing else exists. |
| `dry_run_bounded` | A dry run evaluates at most 200 documents, at most 10 with the AI condition. |
| `paging_complete` | Following `next_cursor` returns every run exactly once, in order; no page exceeds `limit`. |
| `hidden_document_filter` | Filtering by a document the user may not see answers exactly like "no runs". |
| `document_ref_spec` | Id and title are only shown for a document the user may see. |
| `invert_tags` | "any of" / "none of" and "all of [one tag]" / "none of it" are exact opposites (with two tags not: `all_of_two_not_invertible`, the code refuses that). |
| `invert_fk` | Correspondent / type / storage path: "is" / "one of" / "none of" are exact opposites, also without a value. |
| `invert_sources` | The inverted source list matches exactly the sources the original did not; "no condition" means the original matched every source. |
| `exported_trigger_accepted` | After the fix every exported "else" trigger passes the consumption rule. |
| `star_filter_is_neutral` | The added filter `*` does not change which documents match. |
| `bind_to_rule_spec` | After binding, the workflow has an ingestion trigger, each is fixed to this mail rule and lets "Mail" through; others untouched. |
| `cache_bounded` | The suggestion cache never holds more than 64 answers. |

## Findings

**A-F1 (fixed)** – `export.rs` `bare_trigger` (lines 126-151, used by `convert` / `GET /export-ngx`): the exported
"else" workflow for an ingestion trigger had no file name / path / mail rule filter, so paperless-ngx (and
PaperRust `/api/workflows/`) rejects it ("File name, path or mail rule filter are required"). Reachable for an
ingestion trigger restricted by sources only, saved with `"filter_mailrule": null`. Fix: `filter_filename: "*"`
for type 1 (matches every name, meaning unchanged). Lean: `Finding.exported_consumption_trigger_rejected`,
`Finding.reachable`. Test: new cases in `convert_else_workflow` (not run yet). Contract
`docs/contract/automation.md` 3.12 updated.

## Assumptions

Matching semantics restated from `pl-matching/src/workflow.rs` (not proved against it); stored sources are
distinct values out of 1..4 (otherwise `duplicates_would_break_it`); fnmatch `*` matches every name; run table
strictly descending by id and unchanged while paging; cache model counts entries only.

## Not covered

Workflow execution (main/else/skip, AI condition, run history writing), `workflows.rs`, `save_workflows`,
suggestion mining and cache key, `common.rs`, SQL, permissions lookup, JSON parsing, AI call, `convert` as a
whole.

## `#print axioms`

All 14 main theorems and 2 finding theorems: only subsets of `[propext, Classical.choice, Quot.sound]`;
`exported_trigger_accepted` and both findings on none.
