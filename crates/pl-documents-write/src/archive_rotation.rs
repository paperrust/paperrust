//! Correct an existing archive in place, without running the original through consumption.
use pl_consumer::{compute_checksum, medialock::lock_document_rows, reprocess::MediaSwaps};
use pl_core::AppState;
use pl_pdfops::ops::{PageOperation, rotate_archive_pages};
use serde_json::{Map, json};

use crate::auditlog::{self, LogCtx};
use crate::error::{ApiError, ApiResult};
use crate::files::{MediaCfg, MediaLock};
use crate::perms::{OperationNeeds, has_document_permissions_now};
use crate::{docs, drf};

fn invalid(message: &str) -> ApiError {
    ApiError::Validation(drf::non_field(message))
}

fn internal(error: impl std::fmt::Display) -> ApiError {
    ApiError::Uncaught(format!("Archive rotation: {error}"))
}

pub(crate) async fn rotate(
    state: &AppState,
    user_id: i64,
    id: i64,
    expected: &str,
    operations: Vec<PageOperation>,
    log: &LogCtx,
) -> ApiResult<()> {
    let media = MediaCfg::from_config(&state.live_config());
    let mut tx = state.db().begin().await?;
    lock_document_rows(&mut tx, &[id]).await?;
    let needs = OperationNeeds { ownership: true, ..Default::default() };
    if !has_document_permissions_now(&mut tx, user_id, &[id], needs).await? {
        return Err(ApiError::ForbiddenText("Insufficient permissions"));
    }
    let stale = || invalid("Archive missing or changed. Reopen the PDF editor.");
    let doc = docs::load_live(&mut tx, id).await?.ok_or_else(stale)?;
    if doc.archive_checksum.as_deref() != Some(expected) {
        return Err(stale());
    }
    let archive = media.checked_archive_path(&doc).map_err(internal)?.ok_or_else(stale)?;
    let original = media.checked_source_path(&doc).map_err(internal)?;
    let thumb = media.thumbnail_path(&doc);
    let scratch = state.config().scratch_dir.clone();
    let input = archive.clone();
    let checksum = expected.to_owned();
    let (work, output, new_checksum, thumbnail) = tokio::task::spawn_blocking(move || {
        // Never follow an archive alias to the original, or rotate a stale preview.
        if std::fs::canonicalize(&input).map_err(internal)? == std::fs::canonicalize(original).map_err(internal)?
            || compute_checksum(&input).map_err(internal)? != checksum
        {
            return Err(stale());
        }
        let work = tempfile::tempdir_in(scratch).map_err(internal)?;
        let output = work.path().join("archive.pdf");
        rotate_archive_pages(&input, &output, &operations).map_err(|e| invalid(&e.to_string()))?;
        let thumbnail = if operations[0].rotate.unwrap_or_default() % 360 != 0 {
            let renderer = pl_ocr::render::default_renderer();
            Some(pl_ocr::thumbnail::make_thumbnail_from_pdf(renderer.as_ref(), &output, work.path()).map_err(internal)?)
        } else {
            None
        };
        let new_checksum = compute_checksum(&output).map_err(internal)?;
        Ok((work, output, new_checksum, thumbnail))
    })
    .await
    .map_err(internal)??;

    sqlx::query("UPDATE documents_document SET archive_checksum = $2, modified = $3 WHERE id = $1")
        .bind(id as i32)
        .bind(&new_checksum)
        .bind(docs::now_micros())
        .execute(&mut *tx)
        .await?;
    if log.enabled {
        let repr = docs::repr(&mut tx, &doc).await?;
        let mut changes = Map::new();
        changes.insert("archive_checksum".into(), json!([expected, new_checksum]));
        auditlog::write(&mut tx, log, "document", id, &repr, auditlog::UPDATE, changes, Some(json!({"reason": "Rotated archive pages"})))
            .await?;
    }
    let lock = MediaLock::acquire(&media.media_lock).await.map_err(internal)?;
    // Finish the file swap and commit even if the browser disconnects.
    let pool = state.db().clone();
    tokio::spawn(async move {
        let _lock = lock;
        let swaps = tokio::task::spawn_blocking(move || {
            let _work = work;
            let mut swaps = MediaSwaps::default();
            swaps.replace(&output, &archive).map_err(internal)?;
            if let Some(path) = thumbnail
                && let Err(e) = swaps.replace(&path, &thumb)
            {
                swaps.rollback();
                return Err(internal(e));
            }
            Ok(swaps)
        })
        .await
        .map_err(internal)??;
        if let Err(e) = tx.commit().await {
            // A lost commit response does not mean the transaction rolled back.
            let stored = sqlx::query_scalar::<_, Option<String>>("SELECT archive_checksum FROM documents_document WHERE id = $1")
                .bind(id as i32)
                .fetch_one(&pool)
                .await;
            match stored {
                Ok(Some(sum)) if sum == new_checksum => swaps.commit(),
                Ok(Some(sum)) if Some(&sum) == doc.archive_checksum.as_ref() => swaps.rollback(),
                _ => tracing::error!("Archive rotation commit uncertain for document {id}, kept backups: {:?}", swaps.keep_for_later()),
            }
            return Err(ApiError::Database(e));
        }
        swaps.commit();
        Ok(())
    })
    .await
    .map_err(internal)??;
    crate::index::add_or_update(state, &[doc.root_document_id.unwrap_or(id)]).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pl_pdfops::pdf;
    use std::fs;

    // One connection keeps the fixture confined to a temporary table.
    #[tokio::test]
    #[ignore = "requires PAPERRUST_TEST_DATABASE_URL pointing to a disposable PostgreSQL database"]
    async fn archive_rotation_updates_only_the_selected_file() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&std::env::var("PAPERRUST_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let env = pl_core::config::Env::from_pairs([
            ("PAPERRUST_SECRET_KEY", "archive-rotation-test-only-01234567890123"),
            ("PAPERRUST_INDEX_WRITER", "off"),
        ]);
        let mut cfg = pl_core::Config::from_env_map(env).unwrap();
        cfg.originals_dir = tmp.path().join("originals");
        cfg.archive_dir = tmp.path().join("archive");
        cfg.thumbnail_dir = tmp.path().join("thumbnail");
        cfg.media_lock = tmp.path().join(".lock");
        cfg.scratch_dir = tmp.path().to_owned();
        fs::create_dir(&cfg.originals_dir).unwrap();
        fs::create_dir(&cfg.archive_dir).unwrap();
        let source = cfg.originals_dir.join("scan.pdf");
        let archive = cfg.archive_dir.join("scan.pdf");
        fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../../upstream/src/paperless_testing/sample_files/multi-page-digital.pdf"), &source)
            .unwrap();
        pl_pdfops::ops::rotate_pdf(&source, &archive, 90).unwrap();
        let orig = compute_checksum(&source).unwrap();
        let old = compute_checksum(&archive).unwrap();
        sqlx::query(
            "CREATE TEMP TABLE documents_document (
          id int PRIMARY KEY, title text, content text, mime_type text, checksum text, archive_checksum text,
          page_count int, created date, modified timestamptz, added timestamptz, filename text, archive_filename text,
          original_filename text, archive_serial_number int, correspondent_id int, document_type_id int,
          storage_path_id int, owner_id int, root_document_id int, version_label text, version_index int,
          deleted_at timestamptz, restored_at timestamptz, transaction_id uuid)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO documents_document (id,title,content,mime_type,checksum,archive_checksum,
          page_count,created,modified,added,filename,archive_filename) VALUES
          (1,'test','OCR text','application/pdf',$1,$2,3,current_date,now(),now(),'scan.pdf','scan.pdf')",
        )
        .bind(&orig)
        .bind(&old)
        .execute(&pool)
        .await
        .unwrap();
        let state = AppState::with_pool(cfg, pool).unwrap();
        sqlx::raw_sql(
            "CREATE TEMP TABLE auth_user AS SELECT 1 AS id, ''::text AS password,
            NULL::timestamptz AS last_login, true AS is_superuser, 'admin'::text AS username,
            ''::text AS first_name, ''::text AS last_name, ''::text AS email, true AS is_staff,
            true AS is_active, now() AS date_joined;
            CREATE TEMP TABLE auth_user_groups (user_id int, group_id int);
            CREATE TEMP TABLE auth_permission (id int, codename text, content_type_id int);
            CREATE TEMP TABLE django_content_type (id int, app_label text);
            CREATE TEMP TABLE auth_user_user_permissions (user_id int, permission_id int);
            CREATE TEMP TABLE auth_group_permissions (group_id int, permission_id int);",
        )
        .execute(state.db())
        .await
        .unwrap();
        let log = LogCtx::middleware(false, None, None, None, None);
        let ops: Vec<_> = (1..=3).map(|page| PageOperation { page, rotate: Some(if page == 2 { 90 } else { 0 }), doc: Some(0) }).collect();
        assert!(matches!(rotate(&state, 2, 1, &old, ops.clone(), &log).await, Err(ApiError::ForbiddenText(_))));
        rotate(&state, 1, 1, &old, ops.clone(), &log).await.unwrap();
        assert!(rotate(&state, 1, 1, &old, ops, &log).await.is_err());
        assert_eq!(compute_checksum(&source).unwrap(), orig);
        let output = pdf::load(&archive, None).unwrap();
        let rotations: Vec<_> = pdf::page_ids(&output).into_iter().map(|id| pdf::effective_rotation(&output, id)).collect();
        assert_eq!(rotations, [90, 180, 90]);
        let rows: Vec<(String, String, String)> =
            sqlx::query_as("SELECT checksum,archive_checksum,content FROM documents_document").fetch_all(state.db()).await.unwrap();
        assert_eq!(rows, vec![(orig, compute_checksum(&archive).unwrap(), "OCR text".into())]);
    }
}
