//! Audit finding PR-032 against a database: marks in `paperrust_search_dirty` whose transactions
//! commit in another order than their `seq` was drawn. Only a local **test** database (name starts
//! with `pl_` and contains `test`); creates the table and sequence of the migration if missing (not
//! the triggers, which need the Django tables):
//! ```text
//! PAPERRUST_INDEXER_TEST_DATABASE_URL=postgres://paperless:paperless@127.0.0.1:54329/pl_indexer_test \
//!   cargo test -p pl-indexer --test dirty_db -j 2 -- --ignored --test-threads 1
//! ```

use pl_indexer::dirty;
use sqlx::{Connection, PgConnection, PgPool};

fn url() -> String {
    let url = std::env::var("PAPERRUST_INDEXER_TEST_DATABASE_URL").expect("PAPERRUST_INDEXER_TEST_DATABASE_URL");
    let db = url.trim_end_matches('/').rsplit('/').next().unwrap_or("").split('?').next().unwrap_or("").to_string();
    assert!(db.starts_with("pl_") && db.contains("test"), "refusing to run against a non-test database ({db})");
    url
}

const MARK: &str = "INSERT INTO paperrust_search_dirty (doc_id, seq) VALUES ($1, nextval('paperrust_search_dirty_seq')) \
                    ON CONFLICT (doc_id) DO UPDATE SET seq = EXCLUDED.seq, marked = now()";

/// Two documents lose a share. The transaction of document 1 draws its `seq` first but commits
/// only after the rebuild has taken its snapshot (and read the documents); document 2 commits
/// before. The rebuild must clear only the mark it provably covered: document 1 stays noted, so
/// the search keeps using the exact path (count and id list from SQL) until it is re-indexed.
/// Before the fix `DELETE ... WHERE seq <= max(seq)` removed the mark of document 1 as well.
#[tokio::test]
#[ignore = "needs a local test PostgreSQL, see the module comment"]
async fn rebuild_keeps_a_mark_committed_after_its_snapshot() {
    let pool = PgPool::connect(&url()).await.expect("connect");
    sqlx::query("CREATE SEQUENCE IF NOT EXISTS paperrust_search_dirty_seq").execute(&pool).await.unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS paperrust_search_dirty (
            doc_id bigint PRIMARY KEY, seq bigint NOT NULL, marked timestamptz NOT NULL DEFAULT now())",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM paperrust_search_dirty").execute(&pool).await.unwrap();

    // transaction 1: mark of document 1, smaller seq, still open
    let mut slow = PgConnection::connect(&url()).await.unwrap();
    let mut tx1 = slow.begin().await.unwrap();
    sqlx::query(MARK).bind(1_i64).execute(&mut *tx1).await.unwrap();
    // transaction 2: mark of document 2, larger seq, committed
    sqlx::query(MARK).bind(2_i64).execute(&pool).await.unwrap();

    // the rebuild starts: it sees document 2 only, and its read of the documents (which follows)
    // cannot contain the uncommitted change of document 1
    let seen = dirty::snapshot(&pool).await.unwrap().expect("migration present");
    assert_eq!(seen.iter().map(|r| r.0).collect::<Vec<_>>(), vec![2]);
    tx1.commit().await.unwrap();
    let rows: Vec<(i64, i64)> =
        sqlx::query_as("SELECT doc_id, seq FROM paperrust_search_dirty ORDER BY doc_id").fetch_all(&pool).await.unwrap();
    assert!(rows[0].1 < rows[1].1, "document 1 has the smaller seq although it committed later");

    // the rebuild ends
    assert_eq!(dirty::clear_seen(&pool, &seen).await.unwrap(), 1);
    let left: Vec<i64> = sqlx::query_scalar("SELECT doc_id FROM paperrust_search_dirty").fetch_all(&pool).await.unwrap();
    assert_eq!(left, vec![1], "the mark of document 1 must survive the rebuild");
    assert_eq!(dirty::pending_count(&pool).await.unwrap(), 1, "index not clean: searches use the exact path");

    // a mark renewed during the rebuild (new seq) survives as well
    let seen = dirty::snapshot(&pool).await.unwrap().unwrap();
    sqlx::query(MARK).bind(1_i64).execute(&pool).await.unwrap();
    assert_eq!(dirty::clear_seen(&pool, &seen).await.unwrap(), 0);
    assert_eq!(dirty::pending_count(&pool).await.unwrap(), 1);
    sqlx::query("DELETE FROM paperrust_search_dirty").execute(&pool).await.unwrap();
}
