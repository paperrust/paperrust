# Report: pl-classifier (Lean 4)

File `PaperRustProof/Classifier.lean`, namespace `PaperRustProof.Classifier`. Check:
`lake env lean PaperRustProof/Classifier.lean` – no errors, no warnings, no `sorry`, no own axioms.
9 main theorems, no findings, no Rust change.

## What is modelled (`crates/pl-classifier/src`)

`model.rs` (`SingleLabel::predict`, output shapes of `fit_single` / `predict_proba`, `TagModel::predict` with the
tag plan of `train`, `check_target_cells` and the target matrices, `balanced_weights`, the "nothing changed"
test, `le_i32`, `from_bytes`, `load_classifier`), `rng.rs` (`below`, `next_f64` ranges), `metrics.rs` (`f1`).

## Theorems

| # | Theorem | Plain words |
|---|---|---|
| C1 | `prediction_is_best_class` | A suggestion is the class with the highest probability (first on a tie), the index is in range, "none" (-1) is never suggested, and a threshold above 0 was reached. |
| C2 | `proba_count_matches_classes` | Every estimator the training builds returns one probability per class. |
| C3 | `tag_prediction_safe` | Suggested tags are trained tags; with a single tag the class list has 1 or 2 entries, so the lookup cannot fail; -1 is never returned. |
| C4 | `target_matrix_bounded` | A target matrix has at most 2^28 cells, the multiplication cannot overflow, every write is inside it, and the check in `train` covers the matrix really built. |
| C5 | `balanced_weights_defined` | Balanced weights never divide by zero. |
| C6 | `skip_only_when_unchanged` | Training is skipped only if no document is newer, the label hash is the same and the language is the same. |
| C7 | `label_encoding_injective` | A label outside 32 bit is an error, not cut off; different labels give different bytes. |
| C8 | `model_file_checked_before_use` | A model file is used only with valid signature, magic, version and body; the signature is checked first. It is deleted exactly when it was read and rejected, never when missing or unreadable. |
| C9 | `helper_ranges` | `below(n)` is always below `n`; `next_f64` is in [0, 1); F1 never divides by zero and never exceeds 1. |

## Observations (same as numpy/upstream, not changed)

- With a NaN probability (a diverged MLP), index 0 is kept and the threshold does not apply.
- `from_bytes` does no structural check of a correctly signed model; safety of the indices relies on the
  signature plus the shapes `train` produces (C2–C4).

## Assumptions

Probabilities are modelled as ordered integers (only comparisons are used); class lists are free of duplicates;
HMAC, JSON and the file system are given results.

## Not covered

All floating-point arithmetic (Naive Bayes, MLP forward pass and training, softmax, Adam), the vectorizer and
text preprocessing, the generator itself and the rejection loop of `below`, `save` (partial file, rename),
SHA-256, the Adam step counter `t: i32` (would overflow only after about 2 billion batches).

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
