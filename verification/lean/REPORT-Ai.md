# Report: pl-ai (Lean 4)

File `PaperRustProof/Ai.lean`, namespace `PaperRustProof.Ai`. Check:
`lake env lean PaperRustProof/Ai.lean` – no errors, no warnings, no `sorry`, no own axioms.
14 main theorems plus helper and sharpness theorems.

## What is modelled (`crates/pl-ai/src`)

- `chat.rs`: `permitted_documents_filter`, `retain_permitted`, `document_references`.
- `server/chat.rs`: the retrieval part of `run` (filters, query, permitted post-filter, live check through
  `doc_titles`, references).
- `server/mcp_index.rs`: `semantic`; `mcp/knowledge.rs`: how `retrieve` builds citations.
- `vector_store.rs`: `build_where` (before and after AI-1) and `query`.
- `tokenizer.rs`: `available_chunk_size`/`splitter`, `rag_chunk_overlap`, `SentenceSplitter::new`/`for_index`,
  `split_text_metadata_aware`, the full `SentenceSplitter::merge` loop including `close`.
- `mcp/ratelimit.rs`: `prune`, `check_at`, `try_take_at`; `llm.rs`: `read_body_limited`; `node.rs`: `py_find`;
  `similarity.rs`: the transposition loop of `jaro`.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| A1 | `chat_passages_permitted`, `chat_never_leaks` | Every passage the chat model sees belongs to a document the request may use and that still exists, for any index content (stale rows, documents indexed after the snapshot), for either filter choice, restricted or not. |
| A2 | `permitted_filter_spec`, `not_in_needs_post_filter` | On the snapshot, the SQL filter passes a document exactly when it is permitted. `NOT IN` passes documents indexed later; the sharpness example shows the post-filter is needed. |
| A3 | `semantic_passages_permitted` | MCP/ask passages are live, permitted for restricted users (enforced by the post-filter, not by SQL), and limited to `document_ids` when given. |
| A4 | `citations_visible` | Every `ask_documents` citation passed the user's `get_document`. There are at most `max_passages`. |
| A5 | `references_spec` | The reference trailer lists at most 5 documents, each once, all allowed. |
| A6 | `query_params_within_limit`, `fixed_case`, `single_filter_unchanged` | After the AI-1 fix: bound parameters ≤ 32700 + number of filters, within SQLite's 32766 for up to 64 filters. A single filter behaves exactly as before. |
| A7 | `chunk_budget` | prompt + n·(chunk + padding) + num_output ≤ context window. The chunk size is positive and never above `chunk_size_limit`. |
| A8 | `overlap_and_metadata` | `for_index` never refuses its own overlap, and the overlap is below the chunk size. The metadata-aware size never underflows. |
| A9 | `merge_spec`, `overlap_carried`, `merge_error_only_oversized` | The merge ends within 2n+1 iterations. Each chunk is non-empty and ≤ chunk_size tokens. No split is lost. The carried overlap is a suffix of ≤ chunk_overlap tokens. The only error is a single oversized split. |
| A10 | `sliding_window_respected` | For requests at non-decreasing times, at most `limit` accepted requests ever lie within one window (MCP rate limit and the new chat throttle). |
| A11 | `try_take_spec` | `Budget::try_take` takes all or nothing and never exceeds the limit. |
| A12 | `read_limited_spec` | A returned model response is the whole body and at most `MAX_RESPONSE_BYTES`. |
| A13 | `py_find_bounds` | `start_char_idx`/`end_char_idx` stay inside the text, and the chunk really is at that position. |
| A14 | `jaro_transpositions_in_bounds` | The loop `while !b_m[k]` never runs past the end of `b_m`. |

## Findings (fixed; the new tests have not been run)

- **AI-1** `vector_store.rs` `build_where` (around line 111), used by `server/mcp_index.rs` `semantic`: a list
  went to the JSON parameter only if that list alone was longer than `MAX_IN_VALUES`. `semantic` binds the
  permitted filter (up to 32700 inline) plus the `ask` restriction (up to 500) plus embedding and `k`: 33202
  SQLite variables, above 32766. The semantic query failed and `ask` silently fell back to full-text search.
  Reachable for a restricted user with about 32.3k–32.7k ids who passes `documents`. Fix: the inline budget
  counts all parameters bound so far. Lean: `Finding.old_exceeds_sqlite_limit`. Test added to
  `vector_store::tests::large_in_and_not_in_use_json_each`.
- **AUD-4a (from the attack-pattern audit)** `server/chat.rs`: the chat had no throttle. Now 20 requests per user
  per sliding minute (same limit as `/rs/api/v2/ask`, pl-ai's own `mcp::ratelimit::Budget`), DRF-style 429,
  checked before any DB, embedding or LLM work. Counted per process. Test `chat_is_throttled_per_user`.

Contract `docs/contract/pl-ai.md` updated.

## Assumptions

Ids are naturals and sets are lists; the index is a list of rows in distance order; `IN` inline and
`IN json_each` mean the same; `doc_titles`/`live_doc_ids` return a subset of the ids asked for; token counts are
given per split (additivity of the tokenizer is not modelled); times are monotonic and the window is > 0.

## Not covered

`TrailerGuard` (the forged-reference defence; only Rust unit tests), the `TokenTextSplitter` merge,
`compact_and_refine` termination, `is_public_ip` / `validate_and_pin`, request timeouts, prompt template
substitution, the vision, auto-classification, MCP tools and review modules, atomic index rebuild (SQL
transactions), the key-table cap of the rate limiter.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
