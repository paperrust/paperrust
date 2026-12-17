//! Audit findings PR-198, PR-199, PR-200 against a database (behaviour that only exists there).
//! Only a local **test** database (name starts with `pl_` and contains `test`); the tests create a
//! minimal `documents_document` table of their own if the database has none:
//! ```text
//! PAPERRUST_TIMELINE_TEST_DATABASE_URL=postgres://paperless:paperless@127.0.0.1:54329/pl_timeline_test \
//!   cargo test -p pl-timeline --test audit_db -j 2 -- --ignored --test-threads 1
//! ```

use std::collections::BTreeSet;

use chrono::NaiveDate;
use pl_timeline::areas::{AreaValues, MAX_AREAS, Rules, Scope};
use pl_timeline::extract::{DateParse, extract};
use pl_timeline::{refresh, store};
use sqlx::PgPool;

fn url() -> String {
    let url = std::env::var("PAPERRUST_TIMELINE_TEST_DATABASE_URL").expect("PAPERRUST_TIMELINE_TEST_DATABASE_URL");
    let db = url.trim_end_matches('/').rsplit('/').next().unwrap_or("").split('?').next().unwrap_or("").to_string();
    assert!(db.starts_with("pl_") && db.contains("test"), "refusing to run against a non-test database ({db})");
    url
}

async fn pool() -> PgPool {
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(12).connect(&url()).await.expect("connect");
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS documents_document (
            id integer PRIMARY KEY, root_document_id integer, version_index integer, deleted_at timestamptz,
            content text NOT NULL DEFAULT '', created date NOT NULL DEFAULT '2026-01-01',
            modified timestamptz NOT NULL DEFAULT now())",
    )
    .execute(&pool)
    .await
    .expect("documents_document");
    store::migrate(&pool).await.expect("migrate");
    pool
}

const A: &str = "Rechnung. Zahlbar bis 01.02.2030.";
const B: &str = "Neue Fassung. Zahlbar bis 05.03.2031.";

fn dp() -> DateParse {
    DateParse::from_lookup(|_| None)
}

fn expected(content: &str) -> BTreeSet<(String, NaiveDate)> {
    let created = NaiveDate::from_ymd_opt(2026, 1, 1);
    extract(content, created, &dp()).into_iter().map(|f| (f.kind.as_str().to_string(), f.date)).collect()
}

async fn stored(pool: &PgPool, id: i32) -> BTreeSet<(String, NaiveDate)> {
    sqlx::query_as::<_, (String, NaiveDate)>("SELECT kind, date FROM paperrust_doc_date WHERE document_id = $1 AND source = 'content'")
        .bind(id)
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

async fn reset(pool: &PgPool, ids: &[i32]) {
    for t in ["paperrust_doc_date", "paperrust_doc_date_state"] {
        sqlx::query(sqlx::AssertSqlSafe(&*format!("DELETE FROM {t} WHERE document_id = ANY($1)"))).bind(ids).execute(pool).await.unwrap();
    }
    sqlx::query("DELETE FROM documents_document WHERE id = ANY($1)").bind(ids).execute(pool).await.unwrap();
}

/// PR-198: the dates follow the active version – after adding one, after deleting it, after
/// restoring it. Before the fix the root's text was read every time.
#[tokio::test]
#[ignore = "needs a local test PostgreSQL, see the module comment"]
async fn dates_follow_the_active_version() {
    let pool = pool().await;
    let (root, version) = (910_001, 910_002);
    reset(&pool, &[root, version]).await;
    assert_ne!(expected(A), expected(B), "the two texts must give different dates");
    sqlx::query("INSERT INTO documents_document (id, content) VALUES ($1, $2)").bind(root).bind(A).execute(&pool).await.unwrap();
    refresh::refresh_document(&pool, &dp(), i64::from(root)).await.unwrap();
    assert_eq!(stored(&pool, root).await, expected(A));
    assert!(!refresh::stale_ids(&pool, None, 1_000_000).await.unwrap().contains(&i64::from(root)));

    // a new version with another deadline; the root row itself is not touched
    sqlx::query("INSERT INTO documents_document (id, root_document_id, version_index, content) VALUES ($1, $2, 1, $3)")
        .bind(version)
        .bind(root)
        .bind(B)
        .execute(&pool)
        .await
        .unwrap();
    assert!(refresh::stale_ids(&pool, None, 1_000_000).await.unwrap().contains(&i64::from(root)), "new version = outdated");
    // triggered with the version's id, as after an upload
    refresh::refresh_document(&pool, &dp(), i64::from(version)).await.unwrap();
    assert_eq!(stored(&pool, root).await, expected(B), "dates of the new version only");

    // active version deleted (trash): back to the root's text, old dates cleaned up
    sqlx::query("UPDATE documents_document SET deleted_at = now() WHERE id = $1").bind(version).execute(&pool).await.unwrap();
    assert!(refresh::stale_ids(&pool, None, 1_000_000).await.unwrap().contains(&i64::from(root)), "deleted version = outdated");
    assert_eq!(refresh::refresh_stale(&pool, &dp(), Some(&format!("SELECT {root}")), 10).await.unwrap(), 1);
    assert_eq!(stored(&pool, root).await, expected(A));

    // restored
    sqlx::query("UPDATE documents_document SET deleted_at = NULL WHERE id = $1").bind(version).execute(&pool).await.unwrap();
    assert!(refresh::stale_ids(&pool, None, 1_000_000).await.unwrap().contains(&i64::from(root)));
    refresh::refresh_document(&pool, &dp(), i64::from(root)).await.unwrap();
    assert_eq!(stored(&pool, root).await, expected(B));
    reset(&pool, &[root, version]).await;
}

/// PR-199: many extractions of one document at the same time while its text changes. Afterwards the
/// stored dates are the complete set of ONE text state: of the current text, or the state is marked
/// outdated (and the next run fixes it) – never a mixture, never an old state published as current.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a local test PostgreSQL, see the module comment"]
async fn concurrent_extractions_never_mix_or_publish_old_text() {
    let pool = pool().await;
    let id = 910_010;
    reset(&pool, &[id]).await;
    sqlx::query("INSERT INTO documents_document (id, content) VALUES ($1, $2)").bind(id).bind(A).execute(&pool).await.unwrap();
    for round in 0..20 {
        let text = if round % 2 == 0 { B } else { A };
        let mut tasks = Vec::new();
        for _ in 0..6 {
            let p = pool.clone();
            tasks.push(tokio::spawn(async move { refresh::refresh_document(&p, &dp(), i64::from(id)).await.map(|_| ()) }));
        }
        let p = pool.clone();
        tasks.push(tokio::spawn(async move {
            sqlx::query("UPDATE documents_document SET content = $2, modified = clock_timestamp() WHERE id = $1")
                .bind(id)
                .bind(text)
                .execute(&p)
                .await
                .map(|_| ())
                .map_err(pl_timeline::TimelineError::from)
        }));
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        let now = stored(&pool, id).await;
        assert!(now == expected(A) || now == expected(B), "round {round}: mixed dates {now:?}");
        let outdated = refresh::stale_ids(&pool, None, 1_000_000).await.unwrap().contains(&i64::from(id));
        assert!(outdated || now == expected(text), "round {round}: old text published as current");
        refresh::refresh_document(&pool, &dp(), i64::from(id)).await.unwrap();
        assert_eq!(stored(&pool, id).await, expected(text), "round {round}");
    }
    reset(&pool, &[id]).await;
}

/// PR-200: parallel creates at the maximum must not exceed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a local test PostgreSQL, see the module comment"]
async fn parallel_creates_keep_the_area_limit() {
    let pool = pool().await;
    let user = 990_001_i64;
    store::delete_scope(&pool, Scope::User, user).await.unwrap();
    let values = |n: usize| AreaValues {
        name: format!("area {n}"),
        color: "#B7410E".into(),
        icon: "home".into(),
        order: n as i64,
        rules: Rules::default(),
    };
    for n in 0..MAX_AREAS - 1 {
        store::insert_area(&pool, Scope::User, user, &values(n)).await.unwrap();
    }
    let mut tasks = Vec::new();
    for n in 0..8 {
        let p = pool.clone();
        let v = values(1000 + n);
        tasks.push(tokio::spawn(async move { store::insert_area(&p, Scope::User, user, &v).await.is_ok() }));
    }
    let mut created = 0;
    for t in tasks {
        created += usize::from(t.await.unwrap());
    }
    assert_eq!(created, 1, "exactly one of the parallel creates fits");
    assert_eq!(store::list_areas(&pool, Scope::User, user).await.unwrap().len(), MAX_AREAS);
    store::delete_scope(&pool, Scope::User, user).await.unwrap();
}
