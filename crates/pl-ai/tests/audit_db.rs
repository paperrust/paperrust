#![cfg(feature = "server")]
//! Database behaviour behind the audit fixes PR-244, PR-254, PR-326 and PR-327 (locks, fenced
//! updates, atomic claims). Needs a disposable copy of a PaperRust database whose name starts with
//! `pl_ai_test` (the tests write into it):
//! ```text
//! psql -h 127.0.0.1 -p 54329 -U paperless -d postgres -c "CREATE DATABASE pl_ai_test_audit TEMPLATE pl_light_f0"
//! PAPERRUST_AI_DM_TEST_DATABASE_URL=postgres://paperless:paperless@127.0.0.1:54329/pl_ai_test_audit \
//!   cargo test -p pl-ai --features server -j 2 --test audit_db -- --ignored
//! ```

use pl_core::vision::{ItemStatus, Transcript, TranscriptEntry, VisionMode};
use sqlx::{Connection, PgConnection};

async fn connect() -> Option<(String, PgConnection)> {
    let Ok(url) = std::env::var("PAPERRUST_AI_DM_TEST_DATABASE_URL") else {
        eprintln!("SKIP: PAPERRUST_AI_DM_TEST_DATABASE_URL not set");
        return None;
    };
    let name = url.rsplit('/').next().unwrap_or_default().split('?').next().unwrap_or_default().to_string();
    assert!(name.starts_with("pl_ai_test"), "refusing to run against database {name}");
    let mut c = PgConnection::connect(&url).await.expect("connect");
    for (_, sql) in pl_ai::server::migrations::ALL {
        sqlx::raw_sql(*sql).execute(&mut c).await.expect("pl-ai migration");
    }
    Some((url, c))
}

fn transcript(model: &str, accepted: bool) -> Transcript {
    let e = |page, status| TranscriptEntry { page, line: None, bbox: None, ocr_text: "ocr".into(), ai_text: "ai".into(), status };
    Transcript {
        model: model.into(),
        mode: VisionMode::Always,
        entries: vec![e(1, if accepted { ItemStatus::Accepted } else { ItemStatus::Loop }), e(2, ItemStatus::Empty)],
    }
}

/// PR-327 / PR-326: parallel recorders of one document replace each other as a whole (one
/// generation of transcript rows, one visible label); classic-only runs retire the label; a label
/// the user deleted is replaced by a new visible one on the next AI run.
#[tokio::test]
#[ignore = "needs PAPERRUST_AI_DM_TEST_DATABASE_URL (disposable DB copy named pl_ai_test*)"]
async fn transcript_generations_and_label() {
    let Some((url, mut c)) = connect().await else { return };
    let doc: i64 = sqlx::query_scalar("SELECT id::int8 FROM documents_document WHERE deleted_at IS NULL ORDER BY id LIMIT 1")
        .fetch_one(&mut c)
        .await
        .expect("a document");
    let marker = format!("{} (%", pl_ai::server::vision::NOTE_MARKER);
    let visible =
        "SELECT count(*) FROM documents_note WHERE document_id = $1::int4 AND user_id IS NULL AND note LIKE $2 AND deleted_at IS NULL";
    let models = "SELECT count(DISTINCT model) FROM paperrust_ai_transcript WHERE document_id = $1::int4";

    let run = |model: &'static str| {
        let url = url.clone();
        async move {
            let mut conn = PgConnection::connect(&url).await.expect("connect");
            let mut tx = conn.begin().await.expect("begin");
            pl_ai::server::vision::record_on(&mut tx, doc, Some(&transcript(model, true))).await.expect("record");
            tx.commit().await.expect("commit");
        }
    };
    tokio::join!(run("gen-a"), run("gen-b"), run("gen-c"));
    assert_eq!(sqlx::query_scalar::<_, i64>(models).bind(doc).fetch_one(&mut c).await.unwrap(), 1, "one generation only");
    assert_eq!(sqlx::query_scalar::<_, i64>(visible).bind(doc).bind(&marker).fetch_one(&mut c).await.unwrap(), 1, "exactly one label");

    // the user deletes the label; the next AI run makes a visible one again
    sqlx::query("UPDATE documents_note SET deleted_at = now() WHERE document_id = $1::int4 AND user_id IS NULL AND note LIKE $2")
        .bind(doc)
        .bind(&marker)
        .execute(&mut c)
        .await
        .unwrap();
    pl_ai::server::vision::record_on(&mut c, doc, Some(&transcript("gen-d", true))).await.expect("record");
    assert_eq!(sqlx::query_scalar::<_, i64>(visible).bind(doc).bind(&marker).fetch_one(&mut c).await.unwrap(), 1);

    // re-read without accepted AI text, then without any transcript: no visible label, no rows
    pl_ai::server::vision::record_on(&mut c, doc, Some(&transcript("gen-e", false))).await.expect("record");
    assert_eq!(sqlx::query_scalar::<_, i64>(visible).bind(doc).bind(&marker).fetch_one(&mut c).await.unwrap(), 0);
    pl_ai::server::vision::record_on(&mut c, doc, None).await.expect("clear");
    assert_eq!(sqlx::query_scalar::<_, i64>(models).bind(doc).fetch_one(&mut c).await.unwrap(), 0);

    sqlx::query("DELETE FROM documents_note WHERE document_id = $1::int4 AND user_id IS NULL AND note LIKE $2")
        .bind(doc)
        .bind(&marker)
        .execute(&mut c)
        .await
        .unwrap();
}

/// PR-244: the progress of a job document is booked only with the current lease, only while the job
/// runs, and only once per document (the cursor moves forward).
#[tokio::test]
#[ignore = "needs PAPERRUST_AI_DM_TEST_DATABASE_URL (disposable DB copy named pl_ai_test*)"]
async fn job_progress_is_fenced() {
    let Some((_, mut c)) = connect().await else { return };
    let mut tx = c.begin().await.expect("begin");
    sqlx::query("UPDATE paperrust_ai_job SET status = 'interrupted', lease_owner = NULL WHERE status IN ('queued', 'running')")
        .execute(&mut *tx)
        .await
        .unwrap();
    let lease = uuid::Uuid::new_v4();
    let job: i64 = sqlx::query_scalar(
        "INSERT INTO paperrust_ai_job (run_id, mode, filter, status, total, lease_owner, heartbeat) \
         VALUES ($1, 'suggest', '{}'::jsonb, 'running', 10, $2, now()) RETURNING id",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(lease)
    .fetch_one(&mut *tx)
    .await
    .expect("job");
    let book = |doc: i32, lease: uuid::Uuid| {
        sqlx::query(pl_ai::server::review::FENCE_BOOK_SQL).bind(job).bind(1i32).bind(0i32).bind(0i32).bind(doc).bind(0i32).bind(lease)
    };
    let check = |doc: i32, lease: uuid::Uuid| sqlx::query(pl_ai::server::review::FENCE_CHECK_SQL).bind(job).bind(lease).bind(doc);
    assert_eq!(book(5, uuid::Uuid::new_v4()).execute(&mut *tx).await.unwrap().rows_affected(), 0, "foreign lease");
    assert!(check(5, lease).fetch_optional(&mut *tx).await.unwrap().is_some());
    assert_eq!(book(5, lease).execute(&mut *tx).await.unwrap().rows_affected(), 1);
    assert!(check(5, lease).fetch_optional(&mut *tx).await.unwrap().is_none(), "document 5 is already booked");
    assert_eq!(book(5, lease).execute(&mut *tx).await.unwrap().rows_affected(), 0, "second attempt for the same document");
    assert_eq!(book(4, lease).execute(&mut *tx).await.unwrap().rows_affected(), 0, "cursor only moves forward");
    assert_eq!(book(6, lease).execute(&mut *tx).await.unwrap().rows_affected(), 1);
    sqlx::query("UPDATE paperrust_ai_job SET status = 'interrupted', lease_owner = NULL WHERE id = $1")
        .bind(job)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(book(7, lease).execute(&mut *tx).await.unwrap().rows_affected(), 0, "lease lost");
    let (processed, last): (i32, Option<i32>) = sqlx::query_as("SELECT processed, last_document_id FROM paperrust_ai_job WHERE id = $1")
        .bind(job)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!((processed, last), (2, Some(6)));
    tx.rollback().await.expect("rollback");
}

/// PR-254: of several concurrent first requests exactly one wins the claim to enqueue the index build.
#[tokio::test]
#[ignore = "needs PAPERRUST_AI_DM_TEST_DATABASE_URL (disposable DB copy named pl_ai_test*)"]
async fn index_queue_claim_is_won_once() {
    let Some((url, mut c)) = connect().await else { return };
    let key = pl_ai::server::index::QUEUE_CLAIM_KEY;
    sqlx::query("DELETE FROM paperrust_ai_option WHERE key = $1").bind(key).execute(&mut c).await.unwrap();
    let claim = |token: &'static str| {
        let url = url.clone();
        async move {
            let mut conn = PgConnection::connect(&url).await.expect("connect");
            sqlx::query_scalar::<_, String>(pl_ai::server::index::QUEUE_CLAIM_SQL)
                .bind(key)
                .bind(token)
                .fetch_optional(&mut conn)
                .await
                .expect("claim")
                .is_some()
        }
    };
    let (a, b, d) = tokio::join!(claim("a"), claim("b"), claim("c"));
    assert_eq!([a, b, d].iter().filter(|w| **w).count(), 1, "exactly one winner");
    // the claim ages out: after the window the next caller wins again
    sqlx::query("UPDATE paperrust_ai_option SET updated = now() - interval '6 minutes' WHERE key = $1")
        .bind(key)
        .execute(&mut c)
        .await
        .unwrap();
    assert!(claim("e").await);
    sqlx::query("DELETE FROM paperrust_ai_option WHERE key = $1").bind(key).execute(&mut c).await.unwrap();
}
