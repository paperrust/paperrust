# Report: pl-timeline (Lean 4)

File `PaperRustProof/Timeline.lean`, namespace `PaperRustProof.Timeline`. Check:
`lake env lean PaperRustProof/Timeline.lean` – no errors, no warnings, no `sorry`, no own axioms.
11 main theorems, no findings.

## What is modelled (`crates/pl-timeline/src`)

`build.rs` (`items` grouping and span, `DateWindow::needs`, `in_range`, `lanes`, `upcoming`), `store.rs`
(`window_sql` as a row filter, `MAX_AREAS` checks), `history.rs` (`sources_visible`, `withhold_revoked`,
`title_of`), `extract.rs` (confidence arithmetic), `lib.rs` (`has_span`, `is_deadline`).

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| TL1 | `window_keeps_timeline` | Loading only the window's rows changes nothing: every entry in range (by date or span) is still there and identical, and the window produces no entry the full load lacks. |
| TL2 | `window_keeps_upcoming` | Same for "Upcoming" (loaded without spans). |
| – | `spans_flag_is_needed` | Sharpness: without `spans`, a term ending after the range but in range by its span would be lost. |
| TL3 | `span_wellformed` | A span never runs backwards. Only term kinds have one; it ends on the entry date and starts at a `valid_from` or the document date. |
| TL4 | `lanes_spec` | At most `limit` entries are kept and each is shown in at least one lane. Area lanes show only matching entries, "other" only unmatched ones. `truncated` is set exactly when more qualified. |
| TL5 | `upcoming_spec` | "Upcoming" shows exactly the in-range deadlines that are not snoozed past today and, unless asked, not done. |
| TL6 | `withheld_unless_all_visible` | A stored answer text is handed out only if every source and action document is visible now. A source without an id counts as not visible. |
| – | `nothing_visible_withholds` | With nothing visible, every answer that has a source loses its text. |
| TL7 | `title_length` | A conversation title has at most 80 characters. |
| TL8 | `areas_bounded` | A scope never holds more than 50 areas under any sequence of create/delete/replace. |
| TL9 | `confidence_bounds` | Confidence of a detected date is in [0.50, 0.95]. |

## Assumptions

Dates are integers; source/confidence/field are an opaque payload that `items` only copies; area requests arrive
one at a time (scope lock taken as given); confidence in integer hundredths (the `f32` rounding is taken as
exact).

## Not covered

Regular expressions and date parsing of `extract`; SQL of `store.rs` and locking itself; lane order and the
choice of best source inside a group; `fields.rs`, suggestions, the conversation list cursor. Observation, not
changed: `fields.rs::parse_monetary` accepts `inf`/`NaN` through the `f64` parse (values are validated on write
elsewhere).

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
