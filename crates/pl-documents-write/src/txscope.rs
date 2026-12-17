// PaperRust-specific (no upstream counterpart; upstream uses `transaction.on_commit` and has no
// compensation for files moved inside a transaction that later rolls back).
//
//! Scope around ONE database transaction of a write path (audit PR-215, PR-402).
//!
//! Two things must follow the fate of the surrounding transaction although they are not database
//! writes:
//!
//! * **File moves.** `files::update_filename_and_move_files` renames original/archive under an
//!   inner savepoint. Once that savepoint is released the files stay at the new name, even if the
//!   surrounding transaction rolls back later (the rows then point to the old, now empty paths).
//!   Inside a scope every released move is journaled; if the scope ends with an error (a later
//!   step failed or the commit itself failed), the files are moved back, newest first.
//! * **Effects that must only happen for a committed run** (the workflow action "remove
//!   password" starts a background job). Inside a scope they are collected and run only after
//!   the scope ended successfully; a failed or retried attempt drops them.
//!
//! [`run`] must wrap exactly `begin … commit` of one attempt: `Ok` means "committed", `Err`
//! means "nothing of this attempt is in the database". Without an active scope (callers outside
//! this crate that pass their own transaction) both behave as before: moves are final once the
//! savepoint is released, effects run immediately.
//!
//! The scope is a task-local value, so it reaches the nested helpers without changing their
//! signatures. It does not cross `tokio::spawn`.

use std::cell::RefCell;
use std::future::Future;
use std::path::Path;

use crate::files::{FileMove, MediaLock};

type Effect = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Scope {
    moves: Vec<FileMove>,
    after_commit: Vec<Effect>,
}

tokio::task_local! {
    static SCOPE: RefCell<Scope>;
}

/// Is a transaction scope active on this task?
pub(crate) fn active() -> bool {
    SCOPE.try_with(|_| ()).is_ok()
}

/// Journal file moves whose rows are written but whose surrounding transaction is still open.
/// No-op without a scope.
pub(crate) fn record_moves(moves: &[FileMove]) {
    if moves.is_empty() {
        return;
    }
    let _ = SCOPE.try_with(|s| s.borrow_mut().moves.extend(moves.iter().cloned()));
}

/// Run `effect` once the surrounding transaction has committed; immediately without a scope.
pub(crate) fn after_commit(effect: impl FnOnce() + Send + 'static) {
    let mut slot: Option<Effect> = Some(Box::new(effect));
    let _ = SCOPE.try_with(|s| {
        if let Some(e) = slot.take() {
            s.borrow_mut().after_commit.push(e);
        }
    });
    if let Some(e) = slot {
        e();
    }
}

/// Run one transaction attempt (`begin … commit`) inside a scope. A nested call joins the outer
/// scope (the outermost transaction decides).
pub(crate) async fn run<T, E>(media_lock: &Path, attempt: impl Future<Output = Result<T, E>>) -> Result<T, E> {
    if active() {
        return attempt.await;
    }
    let (result, scope) = SCOPE
        .scope(RefCell::new(Scope::default()), async {
            let r = attempt.await;
            let s = SCOPE.with(|s| std::mem::take(&mut *s.borrow_mut()));
            (r, s)
        })
        .await;
    finish(media_lock, result.is_ok(), scope).await;
    result
}

async fn finish(media_lock: &Path, committed: bool, scope: Scope) {
    if committed {
        for effect in scope.after_commit {
            effect();
        }
        return;
    }
    if scope.moves.is_empty() {
        return;
    }
    tracing::warn!(
        target: "paperless.handlers",
        "Transaction rolled back after {} file move(s); moving the files back",
        scope.moves.len()
    );
    // Same lock as the move itself. If it cannot be taken, restoring is still better than leaving
    // the rows pointing to empty paths (`undo_moves` never overwrites).
    let lock = MediaLock::acquire(media_lock).await;
    if let Err(e) = &lock {
        tracing::warn!(target: "paperless.handlers", "media lock for restoring moved files: {e}");
    }
    crate::files::undo_moves(&scope.moves);
    drop(lock);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn moved(root: &Path, from: &str, to: &str, body: &[u8]) -> FileMove {
        let (from, to) = (root.join(from), root.join(to));
        if let Some(p) = to.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(&to, body).unwrap();
        FileMove { from, to, root: root.to_path_buf() }
    }

    /// PR-215: the inner savepoint was released (files at the new name), then the OUTER
    /// transaction fails (later step or commit): original and archive are back at the stored paths.
    #[tokio::test]
    async fn outer_rollback_moves_files_back() {
        let t = tempfile::tempdir().unwrap();
        let lock = t.path().join("media.lock");
        let (orig, arch) = (t.path().join("originals"), t.path().join("archive"));
        let r: Result<(), &str> = run(&lock, async {
            // what update_one does after its savepoint committed
            record_moves(&[moved(&orig, "old/a.pdf", "new/a.pdf", b"orig")]);
            record_moves(&[moved(&arch, "old/a.pdf", "new/a.pdf", b"arch")]);
            Err("outer commit failed")
        })
        .await;
        assert!(r.is_err());
        assert_eq!(std::fs::read(orig.join("old/a.pdf")).unwrap(), b"orig");
        assert_eq!(std::fs::read(arch.join("old/a.pdf")).unwrap(), b"arch");
        assert!(!orig.join("new/a.pdf").exists() && !arch.join("new/a.pdf").exists());
    }

    #[tokio::test]
    async fn committed_scope_keeps_moves() {
        let t = tempfile::tempdir().unwrap();
        let lock = t.path().join("media.lock");
        let r: Result<(), &str> = run(&lock, async {
            record_moves(&[moved(t.path(), "old.pdf", "new.pdf", b"x")]);
            Ok(())
        })
        .await;
        assert!(r.is_ok());
        assert!(t.path().join("new.pdf").is_file() && !t.path().join("old.pdf").exists());
    }

    /// PR-402: an effect of a failed attempt never runs; of the committed attempt exactly once.
    #[tokio::test]
    async fn effects_only_after_commit() {
        let t = tempfile::tempdir().unwrap();
        let lock = t.path().join("media.lock");
        let n = Arc::new(AtomicUsize::new(0));
        for attempt in 1..=3 {
            let c = n.clone();
            let r: Result<(), &str> = run(&lock, async move {
                after_commit(move || {
                    c.fetch_add(1, Ordering::SeqCst);
                });
                // not run while the transaction is open
                if attempt < 3 { Err("deadlock, retried") } else { Ok(()) }
            })
            .await;
            assert_eq!(r.is_ok(), attempt == 3);
            assert_eq!(n.load(Ordering::SeqCst), usize::from(attempt == 3));
        }
    }

    /// Without a scope (foreign callers with their own transaction) the old behaviour stays.
    #[tokio::test]
    async fn no_scope_runs_immediately() {
        let n = Arc::new(AtomicUsize::new(0));
        let c = n.clone();
        assert!(!active());
        after_commit(move || {
            c.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    /// A nested `run` joins the outer scope: the outer failure undoes the inner moves.
    #[tokio::test]
    async fn nested_scope_joins_outer() {
        let t = tempfile::tempdir().unwrap();
        let lock = t.path().join("media.lock");
        let root = t.path().to_path_buf();
        let r: Result<(), &str> = run(&lock, async {
            let inner: Result<(), &str> = run(&lock, async {
                record_moves(&[moved(&root, "a.pdf", "b.pdf", b"x")]);
                Ok(())
            })
            .await;
            assert!(inner.is_ok() && root.join("b.pdf").is_file());
            Err("outer failed")
        })
        .await;
        assert!(r.is_err());
        assert!(root.join("a.pdf").is_file() && !root.join("b.pdf").exists());
    }
}
