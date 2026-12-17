//! Storage-location hook (PaperRust extension, docs/contract/pl-labels.md §number ranges): if a
//! document gets an ASN that lies in a number range, the hook sets the user field "storage location"
//! (name configurable, created once as a text field) to the storage location of the range.
//!
//! * only with the "multiple number ranges" switch on (`pl_labels::ranges`),
//! * a different value set by hand is never overwritten (`ranges::should_write`),
//! * used by the consumer (ASN from barcode or default) and by the document PATCH (pl-documents-write).
//!
//! Errors do not abort ingestion/saving: the hook runs in its own (nested)
//! transaction, is rolled back on errors and only logged.

use serde_json::Value;
use sqlx::PgConnection;

use crate::audit::AuditLog;
use crate::db;

/// What is to be set: (field id, storage location, existing instance).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocationPlan {
    pub field_id: i64,
    pub location: String,
    /// Id of an existing (empty or hook-set) instance, otherwise `None` = create new.
    pub instance_id: Option<i64>,
}

/// Plan for `doc_id` with `asn`; `None` = nothing to do. Creates the field if it is missing.
/// `skip_fields`: fields that the caller sets itself in the same request (never overwrite).
pub async fn plan(
    conn: &mut PgConnection,
    doc_id: i64,
    asn: i64,
    skip_fields: &[i64],
) -> Result<Option<LocationPlan>, pl_labels::LabelError> {
    use pl_labels::ranges;
    let Some(t) = ranges::location_target(conn, asn).await? else { return Ok(None) };
    let Some(field_id) = ranges::ensure_location_field(conn, &t.field_name).await? else {
        tracing::warn!(target: "paperrust.asn_location", "custom field {:?} exists with another data type; location not set", t.field_name);
        return Ok(None);
    };
    if skip_fields.contains(&field_id) {
        return Ok(None);
    }
    let cur = ranges::current_value(conn, doc_id, field_id).await?;
    if !ranges::should_write(cur.as_ref().and_then(|c| c.1.as_deref()), &t) {
        return Ok(None);
    }
    Ok(Some(LocationPlan { field_id, location: t.location, instance_id: cur.map(|c| c.0) }))
}

/// `str(CustomFieldInstance)` of the storage-location instance for the audit entry
/// (`"<field name> : <value>"`, like the entry of a newly created instance).
fn location_repr(field_name: Option<&str>, location: &str) -> String {
    format!("{} : {location}", field_name.unwrap_or_default())
}

/// Consumer: after `apply_overrides` (document is saved, ASN is fixed).
pub async fn apply_on_consume(conn: &mut PgConnection, audit: &AuditLog, doc_id: i64, asn: i64) {
    let r: Result<(), String> = async {
        let mut tx = sqlx::Connection::begin(&mut *conn).await.map_err(|e| e.to_string())?;
        let res: Result<(), String> = async {
            let Some(p) = plan(&mut tx, doc_id, asn, &[]).await.map_err(|e| e.to_string())? else { return Ok(()) };
            match p.instance_id {
                None => {
                    let Some(f) = db::custom_fields(&mut tx, &[p.field_id]).await.map_err(|e| e.to_string())?.into_iter().next() else {
                        return Ok(());
                    };
                    crate::consumer::create_custom_field_instance(&mut tx, audit, doc_id, &f, &Value::String(p.location.clone()))
                        .await
                        .map_err(|e| e.to_string())?;
                }
                Some(id) => {
                    // Audit PR-269: the change of an existing (empty or hook-set) instance leaves
                    // the same audit entry as a change through the API, in this transaction.
                    // The old value is read on the same transaction right before the UPDATE
                    // (plain statements: the table may be a view after the data model stages).
                    let old: Option<String> = sqlx::query_scalar("SELECT value_text FROM documents_customfieldinstance WHERE id = $1")
                        .bind(id as i32)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(|e| e.to_string())?
                        .flatten();
                    sqlx::query("UPDATE documents_customfieldinstance SET value_text = $2 WHERE id = $1")
                        .bind(id as i32)
                        .bind(&p.location)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| e.to_string())?;
                    let name =
                        db::custom_fields(&mut tx, &[p.field_id]).await.map_err(|e| e.to_string())?.into_iter().next().map(|f| f.name);
                    let repr = location_repr(name.as_deref(), &p.location);
                    audit
                        .custom_field_instance_updated(&mut tx, id, "value_text", old, Some(p.location.clone()), &repr)
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
            tracing::info!(target: "paperrust.asn_location", "document {doc_id}: ASN {asn} → location {:?}", p.location);
            Ok(())
        }
        .await;
        match res {
            Ok(()) => tx.commit().await.map_err(|e| e.to_string()),
            Err(e) => {
                let _ = tx.rollback().await;
                Err(e)
            }
        }
    }
    .await;
    if let Err(e) = r {
        tracing::warn!(target: "paperrust.asn_location", "document {doc_id}: could not set location for ASN {asn}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR-269: the audit entry of the hook names field and new value; the diff is only written
    /// for a real change (old value != storage location).
    #[test]
    fn location_change_is_audited_as_value_text_diff() {
        assert_eq!(location_repr(Some("Ablageort"), "Keller A"), "Ablageort : Keller A");
        let d = crate::audit::cfi_update_diff("value_text", None, Some("Keller A".into())).unwrap();
        assert_eq!(d.get("value_text"), Some(&serde_json::json!(["None", "Keller A"])));
        let d = crate::audit::cfi_update_diff("value_text", Some("".into()), Some("Keller A".into())).unwrap();
        assert_eq!(d.get("value_text"), Some(&serde_json::json!(["", "Keller A"])));
        assert!(crate::audit::cfi_update_diff("value_text", Some("Keller A".into()), Some("Keller A".into())).is_none());
    }
}
