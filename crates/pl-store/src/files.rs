//! Files of a document: path, type, name, checksum. Permissions like v1 `download` (document
//! visible); the newest version is delivered (like v1 without `?version=`).

use pl_domain::model::{FileRef, FileVariant};
use pl_domain::{DomainError, DomainResult, Principal};
use uuid::Uuid;

use crate::documents::{self, FileRow};
use crate::{Store, auth, db_err};

/// The file path together with the media directory it was built below. The containment check
/// (audit PR-123: a symlink or junction below a media directory must not lead out of it;
/// `safe_join` only checks the spelling of the stored name) happens where the file is opened
/// (`pl_files::serve::open_within` in the v2 file route): one blocking hop for open, metadata and
/// check instead of a check here and a second open by name there.
fn below(root: &std::path::Path, path: std::path::PathBuf) -> (std::path::PathBuf, Option<std::path::PathBuf>) {
    (path, Some(root.to_path_buf()))
}

pub(crate) async fn file(store: &Store, p: &Principal, uuid: Uuid, variant: FileVariant) -> DomainResult<FileRef> {
    let user = auth::user(p)?;
    let (id, _) = documents::visible_one(store, user, uuid).await?;
    let f: FileRow = documents::latest_files(store, &[id]).await?.remove(&id).ok_or(DomainError::NotFound)?;
    let (orig, arch, thumb) = documents::paths(store, &f).await?;
    let cx = pl_files::docfile::Ctx { db: &store.db, cfg: &store.cfg };
    let root = pl_files::db::load_doc(&store.db, id, false).await.map_err(db_err)?.ok_or(DomainError::NotFound)?;
    let row = f.doc_row();
    let use_archive = match variant {
        FileVariant::Archive => {
            if f.archive_filename.is_none() {
                return Err(DomainError::NotFound);
            }
            true
        }
        FileVariant::Preview => f.archive_filename.is_some(),
        FileVariant::Original => false,
        FileVariant::Thumbnail => {
            let (path, dir) = below(&store.cfg.thumbnail_dir, thumb);
            return Ok(FileRef {
                path,
                content_type: "image/webp".into(),
                filename: format!("{:07}.webp", f.id),
                checksum: None,
                inline: true,
                root: dir,
            });
        }
    };
    let inline = variant == FileVariant::Preview;
    if use_archive {
        let (path, dir) = below(&store.cfg.archive_dir, arch.ok_or(DomainError::NotFound)?);
        let filename = pl_files::docfile::public_filename(cx, &row, &root, true, 0).await.map_err(db_err)?;
        return Ok(FileRef {
            path,
            content_type: "application/pdf".into(),
            filename,
            checksum: f.archive_checksum.clone(),
            inline,
            root: dir,
        });
    }
    let (path, dir) = below(&store.cfg.originals_dir, orig.ok_or(DomainError::NotFound)?);
    let filename = pl_files::docfile::public_filename(cx, &row, &root, false, 0).await.map_err(db_err)?;
    // like v1 serve_file: CSV inline as text, text kinds with charset
    let mut mime = f.mime_type.clone();
    if inline && (mime == "application/csv" || mime == "text/csv") {
        mime = "text/plain".into();
    }
    if matches!(mime.as_str(), "text/plain" | "text/csv" | "application/csv") {
        mime = format!("{mime}; charset=utf-8");
    }
    Ok(FileRef { path, content_type: mime, filename, checksum: Some(f.checksum.clone()), inline, root: dir })
}
