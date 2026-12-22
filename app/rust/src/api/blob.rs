//! Chat attachments: upload a picked file and download one from history.
//!
//! The transfer rides a fresh QUIC stream (proto/blob.proto), so the
//! session's control stream keeps carrying presence and chat while a
//! 100 MB file is in flight. Both functions block on the bridge's
//! runtime, which is what an FRB worker thread is for.

use std::path::{Path, PathBuf};

use parley_core::session as wire;
use parley_proto::{BlobDownload, BlobKind, BlobReply, BlobRequest, BlobUpload};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{timeout, Duration};

use crate::api::{session, settings};

/// Upload one file into a channel's chat. `caption` may be empty.
/// Returns the new attachment id as a string (Dart keeps it for display;
/// the chat echo does the actual rendering).
pub fn upload_chat_file(
    session_id: u32,
    channel_id: u64,
    path: String,
    caption: String,
) -> Result<u64, String> {
    let file = Path::new(&path);
    let meta =
        std::fs::metadata(file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    if !meta.is_file() {
        return Err("that is not a file".into());
    }
    let size = meta.len();
    if size == 0 {
        return Err("the file is empty".into());
    }
    if size > 100 * 1024 * 1024 {
        return Err("the file is larger than 100 MB".into());
    }
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();
    let mime = guess_mime(&name).to_string();
    let conn = session::connection(session_id)?;

    session::rt().block_on(async move {
        let (mut tx, mut rx) = conn.open_bi().await.map_err(|e| format!("open: {e}"))?;
        wire::write_message(
            &mut tx,
            &BlobRequest {
                body: Some(parley_proto::pb::blob_request::Body::Upload(BlobUpload {
                    kind: BlobKind::ChatFile as i32,
                    channel_id,
                    file_name: name,
                    mime,
                    size,
                    caption,
                })),
            },
        )
        .await
        .map_err(|e| format!("request: {e}"))?;

        let mut file = tokio::fs::File::open(file)
            .await
            .map_err(|e| format!("open file: {e}"))?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut left = size;
        while left > 0 {
            let want = buf.len().min(left as usize);
            let read = file
                .read(&mut buf[..want])
                .await
                .map_err(|e| format!("read file: {e}"))?;
            if read == 0 {
                return Err("the file ended during upload".into());
            }
            // A server that predates blob streams accepts the connection
            // but never reads this one. Bound the stalled write so the
            // click fails with a sentence instead of hanging forever.
            timeout(Duration::from_secs(20), tx.write_all(&buf[..read]))
                .await
                .map_err(|_| {
                    "upload stalled — the server may be older than this client".to_string()
                })?
                .map_err(|e| format!("upload: {e}"))?;
            left -= read as u64;
        }
        let _ = tx.finish();

        let reply: BlobReply = timeout(Duration::from_secs(20), wire::read_message(&mut rx))
            .await
            .map_err(|_| "the server did not answer (is it older than this client?)".to_string())?
            .map_err(|e| format!("reply: {e}"))?;
        if !reply.ok {
            return Err(if reply.error.is_empty() {
                "the server refused the file".into()
            } else {
                reply.error
            });
        }
        Ok(reply.file_id)
    })
}

/// Download one attachment to `path` (chosen by the user). Returns the
/// number of bytes written. Overwrites an existing file.
pub fn download_chat_file(session_id: u32, file_id: u64, path: String) -> Result<u64, String> {
    let conn = session::connection(session_id)?;
    session::rt().block_on(async move {
        let (mut tx, mut rx) = conn.open_bi().await.map_err(|e| format!("open: {e}"))?;
        wire::write_message(
            &mut tx,
            &BlobRequest {
                body: Some(parley_proto::pb::blob_request::Body::Download(
                    BlobDownload {
                        target: Some(parley_proto::pb::blob_download::Target::FileId(file_id)),
                    },
                )),
            },
        )
        .await
        .map_err(|e| format!("request: {e}"))?;
        let _ = tx.finish();
        let reply: BlobReply = timeout(Duration::from_secs(20), wire::read_message(&mut rx))
            .await
            .map_err(|_| "the server did not answer (is it older than this client?)".to_string())?
            .map_err(|e| format!("reply: {e}"))?;
        if !reply.ok {
            return Err(if reply.error.is_empty() {
                "the server refused the download".into()
            } else {
                reply.error
            });
        }

        let target = Path::new(&path);
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
        }
        // Write to a sibling temp file and replace the destination only
        // after every byte arrived. An interrupted download must not
        // truncate a file the user already had at that path.
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");
        let tmp = target.with_file_name(format!(".{name}.{file_id}.{}.part", std::process::id()));
        let result: Result<u64, String> = async {
            let mut out = tokio::fs::File::create(&tmp)
                .await
                .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut left = reply.size;
            while left > 0 {
                let want = buf.len().min(left as usize);
                let read = timeout(Duration::from_secs(30), rx.read(&mut buf[..want]))
                    .await
                    .map_err(|_| "the download timed out".to_string())?
                    .map_err(|e| format!("download: {e}"))?
                    .ok_or_else(|| "the download ended early".to_string())?;
                out.write_all(&buf[..read])
                    .await
                    .map_err(|e| format!("write: {e}"))?;
                left -= read as u64;
            }
            out.flush().await.map_err(|e| format!("finish: {e}"))?;
            drop(out);
            if let Err(e) = tokio::fs::rename(&tmp, target).await {
                // Windows refuses to rename over an existing file.
                if target.is_file() {
                    tokio::fs::remove_file(target)
                        .await
                        .map_err(|e| format!("cannot replace {}: {e}", target.display()))?;
                    tokio::fs::rename(&tmp, target)
                        .await
                        .map_err(|e| format!("cannot save {}: {e}", target.display()))?;
                } else {
                    return Err(format!("cannot save {}: {e}", target.display()));
                }
            }
            Ok(reply.size)
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&tmp).await;
        }
        result
    })
}

/// Make one chat attachment available locally for viewing.
///
/// With `auto` true (called when a chat row arrives), the saved
/// auto-download threshold decides: files strictly under it are fetched
/// into the download folder (the Parley folder by default). With `auto`
/// false (the user pressed the attachment), the file is fetched whatever
/// its size. Both paths reuse an existing complete copy and never
/// overwrite a different file with the same name. Returns the local path,
/// or `None` when `auto` skipped the file.
pub fn fetch_chat_file(
    session_id: u32,
    file_id: u64,
    file_name: String,
    size: u64,
    auto: bool,
) -> Result<Option<String>, String> {
    if size == 0 {
        return Err("the file is empty".into());
    }
    let folder = settings::attachment_download_dir();
    let name = safe_file_name(&file_name);
    let selection = choose_attachment_path(&folder, &name, file_id, size)?;
    if let Some(existing) = selection.existing {
        return Ok(Some(existing.to_string_lossy().into_owned()));
    }
    if auto && !settings::should_auto_download(size) {
        return Ok(None);
    }
    download_to_new_file(session_id, file_id, &selection.target, size)?;
    Ok(Some(selection.target.to_string_lossy().into_owned()))
}

/// A filename that stays inside the chosen folder on every platform:
/// path separators are stripped, characters Windows forbids become `_`,
/// and empty/`.`/`..` names fall back to `file`.
fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let base = base.trim();
    let mut cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    while cleaned.ends_with(' ') || cleaned.ends_with('.') {
        cleaned.pop();
    }
    if cleaned.is_empty() {
        "file".to_string()
    } else {
        cleaned
    }
}

fn split_extension(name: &str) -> (&str, String) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    }
}

fn candidate_name(name: &str, file_id: u64, attempt: usize) -> String {
    if attempt == 0 {
        return name.to_string();
    }
    let (stem, ext) = split_extension(name);
    if attempt == 1 {
        format!("{stem}-{file_id}{ext}")
    } else {
        format!("{stem}-{file_id}-{attempt}{ext}")
    }
}

struct AttachmentPath {
    /// An already downloaded copy of the same size, when there is one.
    existing: Option<PathBuf>,
    /// Where a new copy should be written (the first free name).
    target: PathBuf,
}

fn choose_attachment_path(
    folder: &Path,
    name: &str,
    file_id: u64,
    size: u64,
) -> Result<AttachmentPath, String> {
    for attempt in 0..1000 {
        let path = folder.join(candidate_name(name, file_id, attempt));
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() == size => {
                return Ok(AttachmentPath {
                    existing: Some(path),
                    target: PathBuf::new(),
                });
            }
            // A real file with another size: keep it and try a suffixed
            // name instead of overwriting what may be the user's own file.
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(AttachmentPath {
                    existing: None,
                    target: path,
                });
            }
            Err(e) => return Err(format!("cannot check {}: {e}", path.display())),
        }
    }
    Err(format!("too many files named {name}"))
}

/// Stream one attachment into a new file. The bytes land in a hidden
/// `.part` file and are renamed only when complete, so an interrupted
/// download never looks like a cached copy (or clobbers a user file).
fn download_to_new_file(
    session_id: u32,
    file_id: u64,
    target: &Path,
    expected_size: u64,
) -> Result<u64, String> {
    let conn = session::connection(session_id)?;
    let target = target.to_path_buf();
    session::rt().block_on(async move {
        let (mut tx, mut rx) = conn.open_bi().await.map_err(|e| format!("open: {e}"))?;
        wire::write_message(
            &mut tx,
            &BlobRequest {
                body: Some(parley_proto::pb::blob_request::Body::Download(
                    BlobDownload {
                        target: Some(parley_proto::pb::blob_download::Target::FileId(file_id)),
                    },
                )),
            },
        )
        .await
        .map_err(|e| format!("request: {e}"))?;
        let _ = tx.finish();
        let reply: BlobReply = timeout(Duration::from_secs(20), wire::read_message(&mut rx))
            .await
            .map_err(|_| "the server did not answer (is it older than this client?)".to_string())?
            .map_err(|e| format!("reply: {e}"))?;
        if !reply.ok {
            return Err(if reply.error.is_empty() {
                "the server refused the download".into()
            } else {
                reply.error
            });
        }
        if reply.size != expected_size {
            return Err("the attachment changed on the server".into());
        }

        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
        }
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");
        let tmp = target.with_file_name(format!(".{name}.{file_id}.{}.part", std::process::id()));
        let result: Result<u64, String> = async {
            let mut out = tokio::fs::File::create(&tmp)
                .await
                .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut left = reply.size;
            while left > 0 {
                let want = buf.len().min(left as usize);
                let read = timeout(Duration::from_secs(30), rx.read(&mut buf[..want]))
                    .await
                    .map_err(|_| "the download timed out".to_string())?
                    .map_err(|e| format!("download: {e}"))?
                    .ok_or_else(|| "the download ended early".to_string())?;
                out.write_all(&buf[..read])
                    .await
                    .map_err(|e| format!("write: {e}"))?;
                left -= read as u64;
            }
            out.flush().await.map_err(|e| format!("finish: {e}"))?;
            drop(out);
            tokio::fs::rename(&tmp, &target)
                .await
                .map_err(|e| format!("cannot save {}: {e}", target.display()))?;
            Ok(reply.size)
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&tmp).await;
        }
        result
    })
}

/// The shared blob-stream opener used by the soundboard as well.
pub(crate) async fn open_blob(
    conn: &quinn::Connection,
    request: BlobRequest,
) -> Result<(quinn::SendStream, quinn::RecvStream), String> {
    let (mut tx, rx) = conn.open_bi().await.map_err(|e| format!("open: {e}"))?;
    wire::write_message(&mut tx, &request)
        .await
        .map_err(|e| format!("request: {e}"))?;
    Ok((tx, rx))
}

/// A small extension table: enough to give the receiver a sensible icon
/// and the server a stored MIME. Unknown types are octets.
pub(crate) fn guess_mime(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" | "md" | "log" => "text/plain",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "mp3" => "audio/mpeg",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_file_name_stays_a_plain_name() {
        assert_eq!(safe_file_name("holiday.png"), "holiday.png");
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name(r"C:\\Users\\a\\clip.mp4"), "clip.mp4");
        assert_eq!(safe_file_name("what?<a>:b.txt"), "what__a__b.txt");
        assert_eq!(safe_file_name(".."), "file");
        assert_eq!(safe_file_name("   "), "file");
    }

    #[test]
    fn existing_copy_is_reused_and_collisions_get_a_suffix() {
        let dir = std::env::temp_dir().join(format!(
            "parley-blob-paths-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let first = choose_attachment_path(&dir, "photo.png", 7, 100).unwrap();
        assert!(first.existing.is_none());
        assert_eq!(first.target, dir.join("photo.png"));

        std::fs::write(dir.join("photo.png"), vec![1u8; 100]).unwrap();
        let again = choose_attachment_path(&dir, "photo.png", 7, 100).unwrap();
        assert_eq!(
            again.existing.as_deref(),
            Some(dir.join("photo.png").as_path())
        );

        // Same name, different size: never overwrite the user's file.
        std::fs::write(dir.join("photo.png"), b"my own picture").unwrap();
        let other = choose_attachment_path(&dir, "photo.png", 7, 100).unwrap();
        assert!(other.existing.is_none());
        assert_eq!(other.target, dir.join("photo-7.png"));

        // A second different file with the same name tries another suffix.
        std::fs::write(dir.join("photo-7.png"), b"something else").unwrap();
        let third = choose_attachment_path(&dir, "photo.png", 8, 100).unwrap();
        assert!(third.existing.is_none());
        assert_eq!(third.target, dir.join("photo-8.png"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn candidate_name_keeps_the_extension() {
        assert_eq!(candidate_name("note.txt", 3, 0), "note.txt");
        assert_eq!(candidate_name("note.txt", 3, 1), "note-3.txt");
        assert_eq!(candidate_name("note.txt", 3, 2), "note-3-2.txt");
        assert_eq!(candidate_name("README", 3, 1), "README-3");
    }
}
