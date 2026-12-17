//! Enqueue the `process_mail_accounts` task via `pl_core::tasks::send_task` (PostgreSQL queue
//! mounted by pl-server; `PaperlessTask` row like `before_task_publish`).
//!
//! upstream: src/paperless_mail/views.py@v3.4.2 (MailAccountViewSet.process):
//! `process_mail_accounts.apply_async(kwargs={"account_ids": [account.pk]},
//!  headers={"trigger_source": PaperlessTask.TriggerSource.MANUAL})`.

use pl_core::AppState;
use pl_core::tasks::TaskRequest;
use serde_json::json;

use crate::error::ApiResult;

pub const TASK_PROCESS_MAIL_ACCOUNTS: &str = "paperless_mail.tasks.process_mail_accounts";

pub fn process_request(account_ids: &[i32]) -> TaskRequest {
    TaskRequest::new(TASK_PROCESS_MAIL_ACCOUNTS).kwarg("account_ids", json!(account_ids)).trigger_source("manual")
}

/// AUD-D10b: a `process_mail_accounts` task that has not started yet and already covers
/// `account_ids` (same list, or no list at all = every account, like the scheduled run). Only the
/// PaperRust queue (`paperrust_task_queue`) can be asked; any other backend never coalesces.
const WAITING_PROCESS_SQL: &str = "SELECT task_id FROM paperrust_task_queue \
    WHERE task_name = $1 AND state = 'queued' AND attempts = 0 AND NOT revoke_requested AND NOT terminate_requested \
      AND (kwargs -> 'account_ids' = $2::jsonb OR kwargs -> 'account_ids' IS NULL OR kwargs -> 'account_ids' = 'null'::jsonb) \
    ORDER BY id DESC LIMIT 1";

/// The `account_ids` value a waiting task must carry to cover a manual run of `account_ids`.
pub fn waiting_kwarg(account_ids: &[i32]) -> serde_json::Value {
    json!(account_ids)
}

/// Task id of a waiting `process_mail_accounts` task that already covers `account_ids`
/// (AUD-D10b). Errors are logged and count as "none", so the caller enqueues as upstream.
pub async fn waiting_process_task(db: &sqlx::PgPool, account_ids: &[i32]) -> Option<String> {
    let r: Result<Option<String>, sqlx::Error> = async {
        let exists: bool = sqlx::query_scalar("SELECT to_regclass('paperrust_task_queue') IS NOT NULL").fetch_one(db).await?;
        if !exists {
            return Ok(None);
        }
        sqlx::query_scalar(WAITING_PROCESS_SQL).bind(TASK_PROCESS_MAIL_ACCOUNTS).bind(waiting_kwarg(account_ids)).fetch_optional(db).await
    }
    .await;
    match r {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!(target: "pl_mail", "looking for a waiting process_mail_accounts task failed: {e}");
            None
        }
    }
}

pub async fn send_process_mail_accounts(state: &AppState, account_ids: &[i32]) -> ApiResult<String> {
    let id = pl_core::tasks::send_task(state, process_request(account_ids)).await?;
    Ok(id.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pl_core::tasks::{DispatchFuture, Dispatcher, TaskDispatch};
    use uuid::Uuid;

    use super::*;

    #[derive(Default)]
    struct Rec(Mutex<Vec<TaskRequest>>);

    impl TaskDispatch for Rec {
        fn dispatch(&self, req: TaskRequest) -> DispatchFuture<'_> {
            self.0.lock().unwrap().push(req);
            Box::pin(async { Ok(Uuid::nil()) })
        }
    }

    fn state() -> AppState {
        let cfg = pl_core::Config::from_env_map(pl_core::config::Env::from_pairs([(
            "PAPERLESS_SECRET_KEY",
            "pl-mail-tests-only-0123456789abcdefghijklmnopqrstuvwxyz",
        )]))
        .unwrap();
        let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://u:p@127.0.0.1:1/x").unwrap();
        AppState::with_pool(cfg, pool).unwrap()
    }

    #[tokio::test]
    async fn goes_to_dispatcher() {
        let st = state();
        let rec = Arc::new(Rec::default());
        st.set_service(Dispatcher(rec.clone()));
        assert_eq!(send_process_mail_accounts(&st, &[3]).await.unwrap(), Uuid::nil().to_string());
        let got = rec.0.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, TASK_PROCESS_MAIL_ACCOUNTS);
        assert_eq!(got[0].kwargs["account_ids"], json!([3]));
        assert_eq!(got[0].headers["trigger_source"], json!("manual"));
    }

    /// AUD-D10b: only a queued, never delivered, not revoked task of the same name with the same
    /// account list (or for all accounts) counts as "already waiting".
    #[test]
    fn waiting_task_query_shape() {
        assert_eq!(waiting_kwarg(&[4]), json!([4]));
        for part in ["task_name = $1", "state = 'queued'", "attempts = 0", "NOT revoke_requested", "kwargs -> 'account_ids' = $2::jsonb"] {
            assert!(WAITING_PROCESS_SQL.contains(part), "{part}");
        }
    }

    #[test]
    fn request_shape() {
        let r = process_request(&[1, 2]);
        assert_eq!(r.name, TASK_PROCESS_MAIL_ACCOUNTS);
        assert_eq!(r.kwargs["account_ids"], json!([1, 2]));
        assert_eq!(r.headers["trigger_source"], json!("manual"));
        assert!(r.args.is_empty());
    }
}
