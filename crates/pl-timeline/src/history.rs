//! Conversation history of `/ask` per user (`paperrust_ask_conversation`, `paperrust_ask_message`).

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::store::{Visibility, ensure, visible_documents};
use crate::{Result, TimelineError};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Conversation {
    #[serde(skip)]
    pub id: i64,
    pub uuid: Uuid,
    pub title: String,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
    pub message_count: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Message {
    pub uuid: Uuid,
    pub role: String,
    pub content: String,
    pub citations: Value,
    pub actions: Value,
    pub meta: Value,
    pub created: DateTime<Utc>,
}

/// Title from the first question (at most 80 characters).
pub fn title_of(question: &str) -> String {
    let flat = question.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= 80 { flat } else { format!("{}…", flat.chars().take(79).collect::<String>()) }
}

/// Fetch own conversation (`Some(uuid)`, otherwise `NotFound`) or create a new one. → (id, uuid)
pub async fn open(pool: &PgPool, user_id: i64, conversation: Option<Uuid>, question: &str) -> Result<(i64, Uuid)> {
    ensure(pool).await?;
    if let Some(u) = conversation {
        let id: Option<i64> = sqlx::query_scalar("SELECT id FROM paperrust_ask_conversation WHERE uuid = $1 AND user_id = $2")
            .bind(u)
            .bind(user_id as i32)
            .fetch_optional(pool)
            .await?;
        return id.map(|i| (i, u)).ok_or(TimelineError::NotFound);
    }
    let (id, u): (i64, Uuid) = sqlx::query_as("INSERT INTO paperrust_ask_conversation (user_id, title) VALUES ($1, $2) RETURNING id, uuid")
        .bind(user_id as i32)
        .bind(title_of(question))
        .fetch_one(pool)
        .await?;
    Ok((id, u))
}

/// Append message (updates `updated`); `uuid` given (e.g. already announced in the
/// stream) or new. → (uuid, created)
#[allow(clippy::too_many_arguments)]
pub async fn add(
    pool: &PgPool,
    conv: i64,
    uuid: Option<Uuid>,
    role: &str,
    content: &str,
    citations: &Value,
    actions: &Value,
    meta: &Value,
) -> Result<(Uuid, DateTime<Utc>)> {
    let mut tx = pool.begin().await?;
    let r: (Uuid, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO paperrust_ask_message (conversation_id, uuid, role, content, citations, actions, meta)
         VALUES ($1, COALESCE($2, gen_random_uuid()), $3, $4, $5, $6, $7) RETURNING uuid, created",
    )
    .bind(conv)
    .bind(uuid)
    .bind(role)
    .bind(content)
    .bind(citations)
    .bind(actions)
    .bind(meta)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("UPDATE paperrust_ask_conversation SET updated = now() WHERE id = $1").bind(conv).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(r)
}

fn conv_from(r: &sqlx::postgres::PgRow) -> Result<Conversation> {
    Ok(Conversation {
        id: r.try_get("id")?,
        uuid: r.try_get("uuid")?,
        title: r.try_get("title")?,
        created: r.try_get("created")?,
        updated: r.try_get("updated")?,
        message_count: r.try_get("message_count")?,
    })
}

const CONV_COLS: &str = "c.id, c.uuid, c.title, c.created, c.updated, (SELECT count(*) FROM paperrust_ask_message m WHERE m.conversation_id = c.id) AS message_count";

fn cursor_of(c: &Conversation) -> String {
    format!("{}.{}", c.updated.timestamp_micros(), c.id)
}

fn parse_cursor(s: &str) -> Option<(DateTime<Utc>, i64)> {
    let (t, i) = s.split_once('.')?;
    Some((DateTime::from_timestamp_micros(t.parse().ok()?)?, i.parse().ok()?))
}

/// Own conversations, most recently active first. → (page, next cursor)
pub async fn list(pool: &PgPool, user_id: i64, limit: i64, cursor: Option<&str>) -> Result<(Vec<Conversation>, Option<String>)> {
    ensure(pool).await?;
    let after = match cursor {
        Some(c) => Some(parse_cursor(c).ok_or_else(|| crate::invalid("cursor", "Invalid cursor."))?),
        None => None,
    };
    let rows = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "SELECT {CONV_COLS} FROM paperrust_ask_conversation c WHERE c.user_id = $1
            AND ($2::timestamptz IS NULL OR (date_trunc('microseconds', c.updated), c.id) < ($2, $3))
          ORDER BY c.updated DESC, c.id DESC LIMIT $4"
    )))
    .bind(user_id as i32)
    .bind(after.map(|a| a.0))
    .bind(after.map(|a| a.1).unwrap_or(0))
    .bind(limit + 1)
    .fetch_all(pool)
    .await?;
    let mut items: Vec<Conversation> = rows.iter().map(conv_from).collect::<Result<_>>()?;
    let next = if items.len() as i64 > limit {
        items.truncate(limit as usize);
        items.last().map(cursor_of)
    } else {
        None
    };
    Ok((items, next))
}

/// Key set to `true` in [`Message::meta`] when the answer text was withheld ([`withhold_revoked`]).
pub const META_WITHHELD: &str = "content_withheld";

/// Document ids in a stored `citations`/`actions` array (`legacy_id`, `legacy_ids`).
fn document_ids(v: &Value, acc: &mut Vec<i64>) {
    for x in v.as_array().into_iter().flatten() {
        if let Some(i) = x.get("legacy_id").and_then(Value::as_i64) {
            acc.push(i);
        }
        acc.extend(x.get("legacy_ids").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_i64));
    }
}

/// All documents the stored sources and actions of `msgs` refer to.
pub fn referenced_documents(msgs: &[Message]) -> Vec<i64> {
    let mut ids = Vec::new();
    for m in msgs {
        document_ids(&m.citations, &mut ids);
        document_ids(&m.actions, &mut ids);
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Does every source of this answer refer to a document in `visible`? A source without a document
/// id cannot be checked and counts as not visible.
fn sources_visible(m: &Message, visible: &HashSet<i64>) -> bool {
    let cited_ok = m
        .citations
        .as_array()
        .into_iter()
        .flatten()
        .all(|c| c.get("legacy_id").and_then(Value::as_i64).is_some_and(|i| visible.contains(&i)));
    let mut ids = Vec::new();
    document_ids(&m.actions, &mut ids);
    cited_ok && ids.iter().all(|i| visible.contains(i))
}

/// PR-197: do not hand out again an answer text that was derived from a document the user may no
/// longer see. `visible` = the documents among [`referenced_documents`] the user may view NOW
/// (decided by the caller via pl-authz at request time; empty without the document view
/// permission). Returns the number of answers withheld.
///
/// Defined behaviour:
/// * the answer text is generated from ALL sources (citations) of its message, so it cannot be
///   split by source: if at least one source or action document is not visible any more, the whole
///   text is replaced by an empty string and `meta.content_withheld = true` is set (the client
///   shows a notice); the remaining visible sources stay with the caller's own filter;
/// * an answer without sources (nothing found, or no text generated) has no text derived from a
///   document and is returned unchanged;
/// * the user's own messages (`role = "user"`) are never changed.
pub fn withhold_revoked(msgs: &mut [Message], visible: &HashSet<i64>) -> usize {
    let mut withheld = 0;
    for m in msgs.iter_mut().filter(|m| m.role != "user") {
        if sources_visible(m, visible) {
            continue;
        }
        m.content.clear();
        match m.meta.as_object_mut() {
            Some(meta) => {
                meta.insert(META_WITHHELD.into(), Value::Bool(true));
            }
            None => m.meta = serde_json::json!({ META_WITHHELD: true }),
        }
        withheld += 1;
    }
    withheld
}

/// Own conversation with messages, safe to hand out (PR-197): the visibility of all referenced
/// documents is checked in ONE query and [`withhold_revoked`] is applied. `vis` = the caller's
/// document visibility, `None` if they have no document view permission at all (then nothing is
/// visible). Also returns the visible ids, for the caller's filter of sources and actions.
pub async fn get_checked(
    pool: &PgPool,
    user_id: i64,
    uuid: Uuid,
    vis: Option<&Visibility>,
) -> Result<Option<(Conversation, Vec<Message>, HashSet<i64>)>> {
    let Some((conv, mut msgs)) = get(pool, user_id, uuid).await? else {
        return Ok(None);
    };
    let visible = match vis {
        Some(vis) => visible_documents(pool, vis, &referenced_documents(&msgs)).await?,
        None => HashSet::new(),
    };
    withhold_revoked(&mut msgs, &visible);
    Ok(Some((conv, msgs, visible)))
}

/// Own conversation with messages – RAW: the stored answer texts are returned as they were
/// generated. Handing them to a client needs [`get_checked`] (PR-197).
pub async fn get(pool: &PgPool, user_id: i64, uuid: Uuid) -> Result<Option<(Conversation, Vec<Message>)>> {
    ensure(pool).await?;
    let Some(r) = sqlx::query(sqlx::AssertSqlSafe(&*format!("SELECT {CONV_COLS} FROM paperrust_ask_conversation c WHERE c.uuid = $1 AND c.user_id = $2")))
        .bind(uuid)
        .bind(user_id as i32)
        .fetch_optional(pool)
        .await?
    else {
        return Ok(None);
    };
    let c = conv_from(&r)?;
    let msgs = sqlx::query(
        "SELECT uuid, role, content, citations, actions, meta, created FROM paperrust_ask_message WHERE conversation_id = $1 ORDER BY id",
    )
    .bind(c.id)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|m| {
        Ok(Message {
            uuid: m.try_get("uuid")?,
            role: m.try_get("role")?,
            content: m.try_get("content")?,
            citations: m.try_get("citations")?,
            actions: m.try_get("actions")?,
            meta: m.try_get("meta")?,
            created: m.try_get("created")?,
        })
    })
    .collect::<Result<Vec<_>>>()?;
    Ok(Some((c, msgs)))
}

/// Delete own conversation (`false` = not found).
pub async fn delete(pool: &PgPool, user_id: i64, uuid: Uuid) -> Result<bool> {
    ensure(pool).await?;
    let n = sqlx::query("DELETE FROM paperrust_ask_conversation WHERE uuid = $1 AND user_id = $2")
        .bind(uuid)
        .bind(user_id as i32)
        .execute(pool)
        .await?
        .rows_affected();
    Ok(n > 0)
}

/// Delete all own conversations.
pub async fn delete_all(pool: &PgPool, user_id: i64) -> Result<u64> {
    ensure(pool).await?;
    Ok(sqlx::query("DELETE FROM paperrust_ask_conversation WHERE user_id = $1").bind(user_id as i32).execute(pool).await?.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_and_cursor() {
        assert_eq!(title_of("  Wann  ist\n die Rechnung fällig? "), "Wann ist die Rechnung fällig?");
        let long = "x".repeat(200);
        assert_eq!(title_of(&long).chars().count(), 80);
        let c = Conversation { id: 7, uuid: Uuid::nil(), title: "t".into(), created: Utc::now(), updated: Utc::now(), message_count: 0 };
        let (t, i) = parse_cursor(&cursor_of(&c)).unwrap();
        assert_eq!((t.timestamp_micros(), i), (c.updated.timestamp_micros(), 7));
        assert!(parse_cursor("nope").is_none());
    }

    fn msg(role: &str, content: &str, citations: Value, actions: Value) -> Message {
        Message {
            uuid: Uuid::nil(),
            role: role.into(),
            content: content.into(),
            citations,
            actions,
            meta: serde_json::json!({"question": "q"}),
            created: Utc::now(),
        }
    }

    /// PR-197: after access to a source was revoked, the stored answer text is not served again.
    #[test]
    fn answer_text_is_withheld_when_a_source_was_revoked() {
        use serde_json::json;
        let mut msgs = vec![
            msg("user", "What did I earn in March?", json!([]), json!([])),
            // one source, still visible
            msg("assistant", "A: 10 EUR", json!([{"n": 1, "legacy_id": 1}]), json!([])),
            // one source, revoked
            msg("assistant", "B: salary 5000 EUR", json!([{"n": 1, "legacy_id": 2}]), json!([])),
            // several sources, one of them revoked
            msg("assistant", "C: from both", json!([{"n": 1, "legacy_id": 1}, {"n": 2, "legacy_id": 2}]), json!([])),
            // no sources: nothing derived from a document
            msg("assistant", "", json!([]), json!([])),
            // visible source, but an action on a revoked document
            msg("assistant", "E", json!([{"n": 1, "legacy_id": 1}]), json!([{"type": "open_documents", "legacy_ids": [1, 2]}])),
            // a source that cannot be checked
            msg("assistant", "F", json!([{"n": 1}]), json!([])),
        ];
        assert_eq!(referenced_documents(&msgs), vec![1, 2]);
        let visible: HashSet<i64> = [1].into();
        assert_eq!(withhold_revoked(&mut msgs, &visible), 4);
        let texts: Vec<&str> = msgs.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(texts, ["What did I earn in March?", "A: 10 EUR", "", "", "", "", ""]);
        let flags: Vec<bool> = msgs.iter().map(|m| m.meta.get(META_WITHHELD) == Some(&json!(true))).collect();
        assert_eq!(flags, [false, false, true, true, false, true, true]);
        assert_eq!(msgs[2].meta["question"], "q", "the rest of meta stays");

        // global document view permission revoked: nothing is visible
        let mut all = vec![
            msg("user", "question", json!([]), json!([])),
            msg("assistant", "A: 10 EUR", json!([{"n": 1, "legacy_id": 1}]), json!([])),
            msg("assistant", "", json!([]), json!([])),
        ];
        assert_eq!(withhold_revoked(&mut all, &HashSet::new()), 1);
        assert_eq!(all[0].content, "question");
        assert_eq!(all[1].content, "");
        // everything visible: unchanged
        let mut ok = vec![msg("assistant", "A", json!([{"legacy_id": 1}, {"legacy_id": 2}]), json!([{"legacy_id": 2}]))];
        assert_eq!(withhold_revoked(&mut ok, &[1, 2].into()), 0);
        assert_eq!(ok[0].content, "A");
        assert!(ok[0].meta.get(META_WITHHELD).is_none());
    }
}
