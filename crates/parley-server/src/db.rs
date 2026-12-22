//! User accounts: SQLite storage, Argon2id password hashing.
//!
//! 6c: all server access goes through `DbHandle` — a dedicated OS
//! thread owning the Connection (rusqlite is Send + !Sync: exactly one
//! owner, no Mutex, no poisoning, and blocking work — Argon2 verifies,
//! WAL checkpoints — never touches a tokio worker).

use std::path::Path;

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use rusqlite::{Connection, OptionalExtension};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use crate::error::Error;

pub struct Db {
    conn: Connection,
}

/// Three permission tiers. `User` is the ordinary client; `Mod` can
/// manage users and channels but not roles; `Admin` can do everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserRole {
    User,
    Mod,
    Admin,
}

impl UserRole {
    pub fn from_i64(value: i64) -> Self {
        match value {
            2 => Self::Admin,
            1 => Self::Mod,
            _ => Self::User,
        }
    }

    pub fn as_i64(self) -> i64 {
        match self {
            Self::User => 0,
            Self::Mod => 1,
            Self::Admin => 2,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Mod => "mod",
            Self::Admin => "admin",
        }
    }

    /// Admin or mod: access to the management page and its non-role
    /// actions.
    pub fn can_manage(self) -> bool {
        !matches!(self, Self::User)
    }

    pub fn is_admin(self) -> bool {
        matches!(self, Self::Admin)
    }
}

pub struct UserInfo {
    pub id: u32,
    pub username: String,
    pub role: UserRole,
    /// Avatar revision (0 = no avatar). Clients compare it against what
    /// they hold and request the bytes only when it moves.
    pub avatar_version: u64,
}

impl UserInfo {
    pub fn is_admin(&self) -> bool {
        self.role.is_admin()
    }
}

/// One row of the management users table (the DB half; online and voice
/// membership are live session state and are added by the server).
#[derive(Debug, Clone)]
pub struct ManagedUserRow {
    pub id: u32,
    pub username: String,
    pub role: UserRole,
}

/// One chat row. `pinned` survives the 24-hour ephemeral expiry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRow {
    pub id: u64,
    pub channel_id: u64,
    pub user_id: u32,
    pub username: String,
    pub text: String,
    pub timestamp_ms: u64,
    pub pinned: bool,
    /// Attached file (0 = none). The name, size and MIME ride with the
    /// row; the bytes live on disk and are fetched over a blob stream.
    pub attachment_id: u64,
    pub attachment_name: String,
    pub attachment_size: u64,
    pub attachment_mime: String,
}

/// A stored chat attachment: where it sits on disk plus the metadata
/// clients render before downloading it.
#[derive(Debug, Clone)]
pub struct FileRow {
    pub id: u64,
    pub channel_id: u64,
    pub user_id: u32,
    pub name: String,
    pub mime: String,
    pub size: u64,
}

/// A personal sound: the MP3 bytes and the revision presence advertises.
#[derive(Debug, Clone)]
pub struct SoundRow {
    pub version: u64,
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// (id, name, music, ephemeral) per channel (6d, 0.4.3).
pub type ChannelRow = (u64, String, bool, bool);

/// (bytes, mime, revision) per user. Empty bytes + revision 0 means no
/// picture, which clients cache instead of asking again.
pub type AvatarRow = (Vec<u8>, String, u64);

/// How long an unpinned message lives in an ephemeral channel.
pub const EPHEMERAL_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// Session tokens expire after this many days; the same cutoff is used
/// by verification (so expiry is enforced immediately) and by the purge.
const SESSION_TTL_DAYS: i64 = 30;

/// Username bounds shared by bootstrap, CLI and management paths.
const MAX_USERNAME_CHARS: usize = 32;
const MAX_PASSWORD_BYTES: usize = 256;

fn validate_username(username: &str) -> Result<(), Error> {
    if username.is_empty() {
        return Err(Error::Internal("username cannot be empty".into()));
    }
    if username.chars().count() > MAX_USERNAME_CHARS {
        return Err(Error::Internal(format!(
            "username is longer than {MAX_USERNAME_CHARS} characters"
        )));
    }
    if username.chars().any(char::is_control) {
        return Err(Error::Internal(
            "username cannot contain control characters".into(),
        ));
    }
    Ok(())
}

fn validate_password(password: &str) -> Result<(), Error> {
    if password.is_empty() {
        return Err(Error::Internal("password cannot be empty".into()));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(Error::Internal("password is too long".into()));
    }
    Ok(())
}

/// The database holds password hashes and session tokens. SQLite creates
/// it with the process umask (commonly 0644), which leaves both readable
/// by every local account; the WAL sidecars inherit the database's mode.
fn restrict_database_files(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let sidecar = |suffix: &str| {
            let mut name = path.as_os_str().to_os_string();
            name.push(suffix);
            std::path::PathBuf::from(name)
        };
        for candidate in [path.to_path_buf(), sidecar("-wal"), sidecar("-shm")] {
            if candidate.exists()
                && let Err(e) =
                    std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o600))
            {
                tracing::warn!(
                    path = %candidate.display(),
                    error = %e,
                    "could not restrict database permissions"
                );
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        // The server actor and CLI tools may open the same database at
        // once. Wait briefly for a writer instead of failing with BUSY.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        restrict_database_files(path);
        // Seed the default channel only when the schema is created. The
        // management page can delete `general`; re-running the seed on
        // every open would resurrect it at the next restart.
        let first_boot = {
            let mut stmt = conn
                .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'users'")?;
            !stmt.exists([])?
        };
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS users (
                id INTEGER PRIMARY KEY,
                username TEXT NOT NULL UNIQUE,
                password_hash TEXT NOT NULL,
                is_admin INTEGER NOT NULL DEFAULT 0,
                role INTEGER NOT NULL DEFAULT 0,
                avatar BLOB,
                avatar_mime TEXT NOT NULL DEFAULT '',
                avatar_version INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            );
            CREATE TABLE IF NOT EXISTS sessions (
                token TEXT PRIMARY KEY,
                user_id INTEGER NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            );
            CREATE TABLE IF NOT EXISTS channels (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                ephemeral INTEGER NOT NULL DEFAULT 1
            );
            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                channel_id INTEGER NOT NULL,
                user_id INTEGER NOT NULL,
                text TEXT NOT NULL,
                timestamp_ms INTEGER NOT NULL,
                pinned INTEGER NOT NULL DEFAULT 0,
                attachment_id INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                channel_id INTEGER NOT NULL,
                user_id INTEGER NOT NULL,
                name TEXT NOT NULL,
                mime TEXT NOT NULL DEFAULT '',
                size INTEGER NOT NULL,
                created_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sounds (
                user_id INTEGER NOT NULL,
                kind INTEGER NOT NULL,
                version INTEGER NOT NULL,
                mime TEXT NOT NULL DEFAULT '',
                bytes BLOB NOT NULL,
                PRIMARY KEY (user_id, kind)
            );
            CREATE TABLE IF NOT EXISTS sound_revisions (
                user_id INTEGER NOT NULL,
                kind INTEGER NOT NULL,
                version INTEGER NOT NULL,
                PRIMARY KEY (user_id, kind)
            );
            ",
        )?;
        if first_boot {
            conn.execute(
                "INSERT OR IGNORE INTO channels (id, name) VALUES (1, 'general')",
                [],
            )?;
        }
        // Seed the monotonic sound revision counters from existing rows
        // so deleting and re-uploading a cue never reuses an old version.
        conn.execute_batch(
            "INSERT OR IGNORE INTO sound_revisions (user_id, kind, version)
             SELECT user_id, kind, version FROM sounds;",
        )?;
        // 6d migration: channels.mode (0 = speech, 1 = music). CREATE
        // IF NOT EXISTS won't touch an existing table, so ALTER is the
        // path — guarded by a pragma_table_info check so re-running is
        // a no-op.
        let has_mode: bool = {
            let mut stmt =
                conn.prepare("SELECT 1 FROM pragma_table_info('channels') WHERE name = 'mode'")?;
            stmt.exists([])?
        };
        if !has_mode {
            conn.execute_batch("ALTER TABLE channels ADD COLUMN mode INTEGER NOT NULL DEFAULT 0;")?;
        }
        // 0.4.3: disappearing chat. Existing channels start ephemeral,
        // which is the new default.
        let has_ephemeral: bool = {
            let mut stmt = conn
                .prepare("SELECT 1 FROM pragma_table_info('channels') WHERE name = 'ephemeral'")?;
            stmt.exists([])?
        };
        if !has_ephemeral {
            conn.execute_batch(
                "ALTER TABLE channels ADD COLUMN ephemeral INTEGER NOT NULL DEFAULT 1;",
            )?;
        }
        let has_pinned: bool = {
            let mut stmt =
                conn.prepare("SELECT 1 FROM pragma_table_info('messages') WHERE name = 'pinned'")?;
            stmt.exists([])?
        };
        if !has_pinned {
            conn.execute_batch(
                "ALTER TABLE messages ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        // 0.4.9: chat attachments. Existing rows simply have no file.
        let has_attachment: bool = {
            let mut stmt = conn.prepare(
                "SELECT 1 FROM pragma_table_info('messages') WHERE name = 'attachment_id'",
            )?;
            stmt.exists([])?
        };
        if !has_attachment {
            conn.execute_batch(
                "ALTER TABLE messages ADD COLUMN attachment_id INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        // Role migration: older databases only have the is_admin boolean.
        // Admins keep their powers; everyone else starts as a user.
        let has_role: bool = {
            let mut stmt =
                conn.prepare("SELECT 1 FROM pragma_table_info('users') WHERE name = 'role'")?;
            stmt.exists([])?
        };
        if !has_role {
            conn.execute_batch(
                "ALTER TABLE users ADD COLUMN role INTEGER NOT NULL DEFAULT 0;
                 UPDATE users SET role = 2 WHERE is_admin <> 0;",
            )?;
        }
        // Profile pictures: existing databases gain the three columns in
        // place. An account with no picture advertises revision 0, which
        // clients render as initials instead of an image.
        let has_avatar: bool = {
            let mut stmt =
                conn.prepare("SELECT 1 FROM pragma_table_info('users') WHERE name = 'avatar'")?;
            stmt.exists([])?
        };
        if !has_avatar {
            conn.execute_batch(
                "ALTER TABLE users ADD COLUMN avatar BLOB;
                 ALTER TABLE users ADD COLUMN avatar_mime TEXT NOT NULL DEFAULT '';
                 ALTER TABLE users ADD COLUMN avatar_version INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        Ok(Self { conn })
    }

    /// On first boot (empty users table), create an admin account
    /// from PARLEY_ADMIN_PASSWORD. If unset, log a warning.
    pub fn bootstrap_admin(&self) -> Result<(), Error> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))?;
        if count > 0 {
            return Ok(());
        }
        match std::env::var("PARLEY_ADMIN_PASSWORD") {
            Ok(password) => {
                self.create_user("admin", &password, true)?;
                info!("admin account created (username: admin)");
            }
            Err(_) => {
                warn!(
                    "no users and PARLEY_ADMIN_PASSWORD not set — \
                       set it on first boot to create the admin account"
                );
            }
        }
        Ok(())
    }

    /// GC old session tokens (B-bucket): the sessions table grows one
    /// row per login forever otherwise. 30 days is generous — tokens
    /// are re-issued on every password login, so losing an old one
    /// costs a password prompt at worst.
    pub fn purge_stale_sessions(&self) -> Result<(), Error> {
        let n = self.conn.execute(
            "DELETE FROM sessions WHERE created_at < datetime('now', ?1)",
            rusqlite::params![format!("-{SESSION_TTL_DAYS} days")],
        )?;
        if n > 0 {
            info!("purged {n} stale session tokens");
        }
        Ok(())
    }

    /// Compatibility entry point for the CLI and bootstrap: a boolean
    /// admin is still a valid way to create an account.
    pub fn create_user(&self, username: &str, password: &str, is_admin: bool) -> Result<(), Error> {
        let role = if is_admin {
            UserRole::Admin
        } else {
            UserRole::User
        };
        self.create_user_with_role(username, password, role)
    }

    pub fn create_user_with_role(
        &self,
        username: &str,
        password: &str,
        role: UserRole,
    ) -> Result<(), Error> {
        let username = username.trim();
        validate_username(username)?;
        validate_password(password)?;
        let hash = hash_password(password)?;
        self.conn.execute(
            "INSERT INTO users (username, password_hash, is_admin, role) \
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![username, hash, role.is_admin() as i32, role.as_i64()],
        )?;
        Ok(())
    }

    /// Create a channel, returning its id (6b/6d). `music` selects the
    /// stereo/256 kbps profile. No control-plane caller yet — tests
    /// and future tooling use this.
    pub fn create_channel(&self, name: &str, music: bool, ephemeral: bool) -> Result<u64, Error> {
        self.conn.execute(
            "INSERT INTO channels (name, mode, ephemeral) VALUES (?1, ?2, ?3)",
            rusqlite::params![name, music as i32, ephemeral as i32],
        )?;
        Ok(self.conn.last_insert_rowid() as u64)
    }

    pub fn update_channel(
        &self,
        channel_id: u64,
        name: Option<&str>,
        music: Option<bool>,
        ephemeral: Option<bool>,
    ) -> Result<(), Error> {
        let current: Option<(String, i64, i64)> = self
            .conn
            .query_row(
                "SELECT name, mode, ephemeral FROM channels WHERE id = ?1",
                rusqlite::params![channel_id as i64],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((old_name, old_mode, old_ephemeral)) = current else {
            return Err(Error::Internal("channel not found".into()));
        };
        let name = name.unwrap_or(&old_name);
        let music = music.unwrap_or(old_mode != 0);
        let ephemeral = ephemeral.unwrap_or(old_ephemeral != 0);
        self.conn.execute(
            "UPDATE channels SET name = ?1, mode = ?2, ephemeral = ?3 WHERE id = ?4",
            rusqlite::params![name, music as i32, ephemeral as i32, channel_id as i64],
        )?;
        Ok(())
    }

    /// Remove a channel and its chat history. Voice membership is live
    /// server state, not a DB row — the caller must empty the channel
    /// first.
    pub fn delete_channel(&self, channel_id: u64) -> Result<(), Error> {
        let tx = self.conn.unchecked_transaction()?;
        let changed = tx.execute(
            "DELETE FROM channels WHERE id = ?1",
            rusqlite::params![channel_id as i64],
        )?;
        if changed == 0 {
            return Err(Error::Internal("channel not found".into()));
        }
        tx.execute(
            "DELETE FROM messages WHERE channel_id = ?1",
            rusqlite::params![channel_id as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Returns Some(UserInfo) on success, None on bad credentials.
    pub fn verify_user(&self, username: &str, password: &str) -> Result<Option<UserInfo>, Error> {
        let row: Option<(i64, String, String, i64, i64)> = self
            .conn
            .query_row(
                "SELECT id, username, password_hash, role, avatar_version \
                 FROM users WHERE username = ?1",
                rusqlite::params![username],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;

        match row {
            Some((id, name, hash, role, avatar_version)) => {
                if verify_password(password, &hash)? {
                    Ok(Some(UserInfo {
                        id: id as u32,
                        username: name,
                        role: UserRole::from_i64(role),
                        avatar_version: avatar_version as u64,
                    }))
                } else {
                    Ok(None)
                }
            }
            None => Ok(None),
        }
    }

    pub fn create_session(&self, user_id: u32) -> Result<String, Error> {
        use rand_core::{OsRng, RngCore};
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        let token = hex::encode(bytes);
        self.conn.execute(
            "INSERT INTO sessions (token, user_id) VALUES (?1, ?2)",
            rusqlite::params![token, user_id as i64],
        )?;
        Ok(token)
    }

    pub fn verify_session_token(&self, token: &str) -> Result<Option<UserInfo>, Error> {
        let row: Option<(i64, String, i64, i64)> = self
            .conn
            .query_row(
                "SELECT u.id, u.username, u.role, u.avatar_version FROM sessions s
                 JOIN users u ON u.id = s.user_id
                 WHERE s.token = ?1 AND s.created_at >= datetime('now', ?2)",
                rusqlite::params![token, format!("-{SESSION_TTL_DAYS} days")],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        match row {
            Some((id, name, role, avatar_version)) => Ok(Some(UserInfo {
                id: id as u32,
                username: name,
                role: UserRole::from_i64(role),
                avatar_version: avatar_version as u64,
            })),
            None => Ok(None),
        }
    }

    /// Check a password against an account id. Profile changes use this
    /// instead of looking the account up by username: a rename from one
    /// device must not make the current password fail on another.
    pub fn verify_password_for_user(&self, user_id: u32, password: &str) -> Result<bool, Error> {
        let hash: Option<String> = self
            .conn
            .query_row(
                "SELECT password_hash FROM users WHERE id = ?1",
                rusqlite::params![user_id as i64],
                |row| row.get(0),
            )
            .optional()?;
        match hash {
            Some(hash) => verify_password(password, &hash),
            None => Ok(false),
        }
    }

    /// Every account, for the management page.
    pub fn list_users(&self) -> Result<Vec<ManagedUserRow>, Error> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, username, role FROM users ORDER BY username COLLATE NOCASE, id")?;
        let rows = stmt.query_map([], |row| {
            Ok(ManagedUserRow {
                id: row.get::<_, i64>(0)? as u32,
                username: row.get(1)?,
                role: UserRole::from_i64(row.get(2)?),
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn get_user(&self, user_id: u32) -> Result<Option<ManagedUserRow>, Error> {
        let row = self
            .conn
            .query_row(
                "SELECT id, username, role FROM users WHERE id = ?1",
                rusqlite::params![user_id as i64],
                |row| {
                    Ok(ManagedUserRow {
                        id: row.get::<_, i64>(0)? as u32,
                        username: row.get(1)?,
                        role: UserRole::from_i64(row.get(2)?),
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// The account's avatar bytes, MIME and revision. `None` only when
    /// the user id does not exist; an account without a picture returns
    /// empty bytes and version 0, which clients cache as "none".
    pub fn avatar(&self, user_id: u32) -> Result<Option<AvatarRow>, Error> {
        let row: Option<(Option<Vec<u8>>, String, i64)> = self
            .conn
            .query_row(
                "SELECT avatar, avatar_mime, avatar_version FROM users WHERE id = ?1",
                rusqlite::params![user_id as i64],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        Ok(row.map(|(bytes, mime, version)| (bytes.unwrap_or_default(), mime, version as u64)))
    }

    /// Replace (or clear, with `bytes = None`) the avatar and bump its
    /// revision. Returns the new revision. The version is what tells a
    /// connected client its cached copy is stale.
    pub fn set_avatar(&self, user_id: u32, bytes: Option<&[u8]>, mime: &str) -> Result<u64, Error> {
        let changed = self.conn.execute(
            "UPDATE users SET avatar = ?1, avatar_mime = ?2,
             avatar_version = avatar_version + 1 WHERE id = ?3",
            rusqlite::params![bytes, mime, user_id as i64],
        )?;
        if changed == 0 {
            return Err(Error::Internal("user not found".into()));
        }
        let version: i64 = self.conn.query_row(
            "SELECT avatar_version FROM users WHERE id = ?1",
            rusqlite::params![user_id as i64],
            |row| row.get(0),
        )?;
        Ok(version as u64)
    }

    /// Apply only the fields that were provided. The role guard runs in
    /// the same statement as the change, so two admins demoting each other
    /// cannot both see "there is another admin" and leave the server with
    /// none.
    pub fn update_user(
        &self,
        user_id: u32,
        username: Option<&str>,
        password: Option<&str>,
        role: Option<UserRole>,
    ) -> Result<(), Error> {
        let tx = self.conn.unchecked_transaction()?;
        let exists: bool = tx
            .query_row(
                "SELECT 1 FROM users WHERE id = ?1",
                rusqlite::params![user_id as i64],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !exists {
            return Err(Error::Internal("user not found".into()));
        }
        if let Some(name) = username {
            let name = name.trim();
            validate_username(name)?;
            tx.execute(
                "UPDATE users SET username = ?1 WHERE id = ?2",
                rusqlite::params![name, user_id as i64],
            )?;
        }
        if let Some(password) = password {
            validate_password(password)?;
            let hash = hash_password(password)?;
            tx.execute(
                "UPDATE users SET password_hash = ?1 WHERE id = ?2",
                rusqlite::params![hash, user_id as i64],
            )?;
        }
        if let Some(role) = role {
            let changed = tx.execute(
                "UPDATE users SET role = ?1, is_admin = ?2 WHERE id = ?3
                 AND (?1 = 2 OR role <> 2
                      OR (SELECT COUNT(*) FROM users WHERE role = 2) > 1)",
                rusqlite::params![role.as_i64(), role.is_admin() as i32, user_id as i64],
            )?;
            if changed == 0 {
                return Err(Error::Internal("cannot demote the last admin".into()));
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Delete an account and its session tokens. The last admin cannot be
    /// deleted (same guard shape as the role update). Chat rows stay; the
    /// history join simply stops naming the account.
    pub fn delete_user(&self, user_id: u32) -> Result<(), Error> {
        let tx = self.conn.unchecked_transaction()?;
        let changed = tx.execute(
            "DELETE FROM users WHERE id = ?1
             AND (role <> 2 OR (SELECT COUNT(*) FROM users WHERE role = 2) > 1)",
            rusqlite::params![user_id as i64],
        )?;
        if changed == 0 {
            let exists: bool = tx
                .query_row(
                    "SELECT 1 FROM users WHERE id = ?1",
                    rusqlite::params![user_id as i64],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            return Err(Error::Internal(if exists {
                "cannot remove the last admin".into()
            } else {
                "user not found".into()
            }));
        }
        tx.execute(
            "DELETE FROM sessions WHERE user_id = ?1",
            rusqlite::params![user_id as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_channels(&self) -> Result<Vec<ChannelRow>, Error> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name, mode, ephemeral FROM channels ORDER BY id")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)? as u64,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)? != 0,
                row.get::<_, i64>(3)? != 0,
            ))
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn insert_message(
        &self,
        channel_id: u64,
        user_id: u32,
        text: &str,
    ) -> Result<(u64, u64, String), Error> {
        let ts = now_ms() as i64;
        self.conn.execute(
            "INSERT INTO messages (channel_id, user_id, text, timestamp_ms) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![channel_id as i64, user_id, text, ts],
        )?;
        let id = self.conn.last_insert_rowid() as u64;
        Ok((id, ts as u64, String::new()))
    }

    /// Fetch up to `limit` messages in `channel_id`, older than
    /// `before_message_id` (0 = newest). Returns oldest-first.
    pub fn fetch_history(
        &self,
        channel_id: u64,
        limit: u32,
        before_message_id: u64,
    ) -> Result<Vec<MessageRow>, Error> {
        let cutoff = now_ms().saturating_sub(EPHEMERAL_TTL_MS) as i64;
        // The expiry filter is applied on read as well as by the purge
        // task, so a message can never reappear between two sweeps.
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.channel_id, m.user_id, u.username, m.text, m.timestamp_ms, m.pinned,
                    m.attachment_id, COALESCE(f.name, ''), COALESCE(f.size, 0),
                    COALESCE(f.mime, '')
             FROM messages m LEFT JOIN users u ON u.id = m.user_id
             JOIN channels c ON c.id = m.channel_id
             LEFT JOIN files f ON f.id = m.attachment_id
             WHERE m.channel_id = ?1 AND (?2 = 0 OR m.id < ?2)
               AND (m.pinned <> 0 OR c.ephemeral = 0 OR m.timestamp_ms >= ?4)
             ORDER BY m.id DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            rusqlite::params![channel_id as i64, before_message_id as i64, limit, cutoff],
            |row| {
                Ok(MessageRow {
                    id: row.get::<_, i64>(0)? as u64,
                    channel_id: row.get::<_, i64>(1)? as u64,
                    user_id: row.get::<_, i32>(2)? as u32,
                    username: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    text: row.get(4)?,
                    timestamp_ms: row.get::<_, i64>(5)? as u64,
                    pinned: row.get::<_, i64>(6)? != 0,
                    attachment_id: row.get::<_, i64>(7)? as u64,
                    attachment_name: row.get(8)?,
                    attachment_size: row.get::<_, i64>(9)? as u64,
                    attachment_mime: row.get(10)?,
                })
            },
        )?;
        let mut out: Vec<_> = rows.collect::<Result<Vec<_>, _>>()?;
        out.reverse(); // oldest first
        Ok(out)
    }

    /// Pin or unpin one message. Returns the updated row (for the
    /// broadcast) or None when the id is unknown.
    pub fn set_message_pinned(
        &self,
        message_id: u64,
        pinned: bool,
    ) -> Result<Option<MessageRow>, Error> {
        let changed = self.conn.execute(
            "UPDATE messages SET pinned = ?2 WHERE id = ?1",
            rusqlite::params![message_id as i64, pinned as i32],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let row = self
            .conn
            .query_row(
                "SELECT m.id, m.channel_id, m.user_id, u.username, m.text, m.timestamp_ms, m.pinned,
                        m.attachment_id, COALESCE(f.name, ''), COALESCE(f.size, 0),
                        COALESCE(f.mime, '')
                 FROM messages m LEFT JOIN users u ON u.id = m.user_id
                 LEFT JOIN files f ON f.id = m.attachment_id
                 WHERE m.id = ?1",
                rusqlite::params![message_id as i64],
                |row| {
                    Ok(MessageRow {
                        id: row.get::<_, i64>(0)? as u64,
                        channel_id: row.get::<_, i64>(1)? as u64,
                        user_id: row.get::<_, i32>(2)? as u32,
                        username: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                        text: row.get(4)?,
                        timestamp_ms: row.get::<_, i64>(5)? as u64,
                        pinned: row.get::<_, i64>(6)? != 0,
                        attachment_id: row.get::<_, i64>(7)? as u64,
                        attachment_name: row.get(8)?,
                        attachment_size: row.get::<_, i64>(9)? as u64,
                        attachment_mime: row.get(10)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Drop unpinned messages older than the ephemeral TTL in channels
    /// that still have disappearing chat on. Returns how many rows went.
    /// Attached files are cleaned separately by [`Self::orphan_files`],
    /// which reports the ids whose bytes can leave the disk.
    pub fn purge_expired_messages(&self) -> Result<u64, Error> {
        let cutoff = now_ms().saturating_sub(EPHEMERAL_TTL_MS) as i64;
        let removed = self.conn.execute(
            "DELETE FROM messages
             WHERE pinned = 0 AND timestamp_ms < ?1
               AND channel_id IN (SELECT id FROM channels WHERE ephemeral <> 0)",
            rusqlite::params![cutoff],
        )?;
        Ok(removed as u64)
    }

    /// Delete attachment rows no message points at any more (an expired
    /// or deleted message). Returns their ids so the caller can remove
    /// the disk files. Rows are removed in the same transaction, so two
    /// concurrent sweeps cannot hand the same id out twice.
    pub fn orphan_files(&self) -> Result<Vec<u64>, Error> {
        let tx = self.conn.unchecked_transaction()?;
        let ids: Vec<u64> = {
            let mut stmt = tx.prepare(
                "SELECT id FROM files
                 WHERE id NOT IN (SELECT attachment_id FROM messages WHERE attachment_id <> 0)",
            )?;
            let rows = stmt.query_map([], |row| Ok(row.get::<_, i64>(0)? as u64))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for id in &ids {
            tx.execute(
                "DELETE FROM files WHERE id = ?1",
                rusqlite::params![*id as i64],
            )?;
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Remove one chat row. Used when an attachment's metadata was
    /// committed but its bytes could not be moved into place: the row
    /// would otherwise advertise a file nobody can download. Any file
    /// row it pointed at becomes an orphan and the periodic sweep
    /// removes it.
    pub fn delete_message(&self, message_id: u64) -> Result<bool, Error> {
        let removed = self.conn.execute(
            "DELETE FROM messages WHERE id = ?1",
            rusqlite::params![message_id as i64],
        )?;
        Ok(removed > 0)
    }

    /// Store an uploaded file's metadata and the chat row that announces
    /// it, in one transaction. Returns (message id, timestamp, file id).
    pub fn insert_file_message(
        &self,
        channel_id: u64,
        user_id: u32,
        text: &str,
        name: &str,
        mime: &str,
        size: u64,
    ) -> Result<(u64, u64, u64), Error> {
        let tx = self.conn.unchecked_transaction()?;
        let ts = now_ms() as i64;
        tx.execute(
            "INSERT INTO files (channel_id, user_id, name, mime, size, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![channel_id as i64, user_id, name, mime, size as i64, ts],
        )?;
        let file_id = tx.last_insert_rowid() as u64;
        tx.execute(
            "INSERT INTO messages (channel_id, user_id, text, timestamp_ms, attachment_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![channel_id as i64, user_id, text, ts, file_id as i64],
        )?;
        let message_id = tx.last_insert_rowid() as u64;
        tx.commit()?;
        Ok((message_id, ts as u64, file_id))
    }

    /// One attachment's metadata, or None when the id is unknown.
    pub fn file(&self, file_id: u64) -> Result<Option<FileRow>, Error> {
        let row = self
            .conn
            .query_row(
                "SELECT id, channel_id, user_id, name, mime, size FROM files WHERE id = ?1",
                rusqlite::params![file_id as i64],
                |row| {
                    Ok(FileRow {
                        id: row.get::<_, i64>(0)? as u64,
                        channel_id: row.get::<_, i64>(1)? as u64,
                        user_id: row.get::<_, i32>(2)? as u32,
                        name: row.get(3)?,
                        mime: row.get(4)?,
                        size: row.get::<_, i64>(5)? as u64,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// (join, leave, afk) revisions for one account; 0 means no sound.
    pub fn sound_versions(&self, user_id: u32) -> Result<(u64, u64, u64), Error> {
        let mut out = [0u64; 3];
        let mut stmt = self.conn.prepare(
            "SELECT kind, version FROM sounds WHERE user_id = ?1 AND kind BETWEEN 1 AND 3",
        )?;
        let rows = stmt.query_map(rusqlite::params![user_id as i64], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let row = row?;
            if let Some(slot) = out.get_mut(row.0 as usize - 1) {
                *slot = row.1 as u64;
            }
        }
        Ok((out[0], out[1], out[2]))
    }

    /// Replace (Some) or remove (None) one personal sound. Removing the
    /// row makes the advertised revision 0, which every client already
    /// reads as "no custom sound". The internal revision counter stays
    /// monotonic across a removal, so a later re-upload gets a new
    /// version instead of reusing one an offline client may have cached.
    pub fn set_sound(
        &self,
        user_id: u32,
        kind: u32,
        bytes: Option<&[u8]>,
        mime: &str,
    ) -> Result<u64, Error> {
        let Some(bytes) = bytes else {
            self.conn.execute(
                "DELETE FROM sounds WHERE user_id = ?1 AND kind = ?2",
                rusqlite::params![user_id as i64, kind as i64],
            )?;
            return Ok(0);
        };
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO sound_revisions (user_id, kind, version) VALUES (?1, ?2, 1)
             ON CONFLICT(user_id, kind) DO UPDATE SET version = version + 1",
            rusqlite::params![user_id as i64, kind as i64],
        )?;
        let version: i64 = tx.query_row(
            "SELECT version FROM sound_revisions WHERE user_id = ?1 AND kind = ?2",
            rusqlite::params![user_id as i64, kind as i64],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO sounds (user_id, kind, version, mime, bytes)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(user_id, kind) DO UPDATE SET
               version = excluded.version,
               mime = excluded.mime,
               bytes = excluded.bytes",
            rusqlite::params![user_id as i64, kind as i64, version, mime, bytes],
        )?;
        tx.commit()?;
        Ok(version as u64)
    }

    /// One personal sound for download.
    pub fn sound(&self, user_id: u32, kind: u32) -> Result<Option<SoundRow>, Error> {
        let row = self
            .conn
            .query_row(
                "SELECT version, mime, bytes FROM sounds WHERE user_id = ?1 AND kind = ?2",
                rusqlite::params![user_id as i64, kind as i64],
                |row| {
                    Ok(SoundRow {
                        version: row.get::<_, i64>(0)? as u64,
                        mime: row.get(1)?,
                        bytes: row.get(2)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn channel_exists(&self, channel_id: u64) -> Result<bool, Error> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM channels WHERE id = ?1",
                rusqlite::params![channel_id as i64],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Actor dispatch: run one request against the owned Connection
    /// and send the reply. Private — only the actor thread calls this.
    fn dispatch(&mut self, cmd: DbCmd) {
        match cmd {
            DbCmd::VerifyUser {
                username,
                password,
                reply,
            } => {
                let _ = reply.send(self.verify_user(&username, &password));
            }
            DbCmd::VerifyToken { token, reply } => {
                let _ = reply.send(self.verify_session_token(&token));
            }
            DbCmd::VerifyPasswordForUser {
                user_id,
                password,
                reply,
            } => {
                let _ = reply.send(self.verify_password_for_user(user_id, &password));
            }
            DbCmd::CreateSession { user_id, reply } => {
                let _ = reply.send(self.create_session(user_id));
            }
            DbCmd::ListChannels { reply } => {
                let _ = reply.send(self.list_channels());
            }
            DbCmd::ChannelExists { channel_id, reply } => {
                let _ = reply.send(self.channel_exists(channel_id));
            }
            DbCmd::InsertMessage {
                channel_id,
                user_id,
                text,
                reply,
            } => {
                let _ = reply.send(self.insert_message(channel_id, user_id, &text));
            }
            DbCmd::FetchHistory {
                channel_id,
                limit,
                before_message_id,
                reply,
            } => {
                let _ = reply.send(self.fetch_history(channel_id, limit, before_message_id));
            }
            DbCmd::ListUsers { reply } => {
                let _ = reply.send(self.list_users());
            }
            DbCmd::GetUser { user_id, reply } => {
                let _ = reply.send(self.get_user(user_id));
            }
            DbCmd::Avatar { user_id, reply } => {
                let _ = reply.send(self.avatar(user_id));
            }
            DbCmd::SetAvatar {
                user_id,
                bytes,
                mime,
                reply,
            } => {
                let _ = reply.send(self.set_avatar(user_id, bytes.as_deref(), &mime));
            }
            DbCmd::CreateUser {
                username,
                password,
                role,
                reply,
            } => {
                let _ = reply.send(self.create_user_with_role(&username, &password, role));
            }
            DbCmd::UpdateUser {
                user_id,
                username,
                password,
                role,
                reply,
            } => {
                let _ = reply.send(self.update_user(
                    user_id,
                    username.as_deref(),
                    password.as_deref(),
                    role,
                ));
            }
            DbCmd::DeleteUser { user_id, reply } => {
                let _ = reply.send(self.delete_user(user_id));
            }
            DbCmd::SetMessagePinned {
                message_id,
                pinned,
                reply,
            } => {
                let _ = reply.send(self.set_message_pinned(message_id, pinned));
            }
            DbCmd::PurgeExpiredMessages { reply } => {
                let _ = reply.send(self.purge_expired_messages());
            }
            DbCmd::PurgeStaleSessions { reply } => {
                let _ = reply.send(self.purge_stale_sessions());
            }
            DbCmd::OrphanFiles { reply } => {
                let _ = reply.send(self.orphan_files());
            }
            DbCmd::DeleteMessage { message_id, reply } => {
                let _ = reply.send(self.delete_message(message_id));
            }
            DbCmd::InsertFileMessage {
                channel_id,
                user_id,
                text,
                name,
                mime,
                size,
                reply,
            } => {
                let _ = reply
                    .send(self.insert_file_message(channel_id, user_id, &text, &name, &mime, size));
            }
            DbCmd::File { file_id, reply } => {
                let _ = reply.send(self.file(file_id));
            }
            DbCmd::SoundVersions { user_id, reply } => {
                let _ = reply.send(self.sound_versions(user_id));
            }
            DbCmd::SetSound {
                user_id,
                kind,
                bytes,
                mime,
                reply,
            } => {
                let _ = reply.send(self.set_sound(user_id, kind, bytes.as_deref(), &mime));
            }
            DbCmd::Sound {
                user_id,
                kind,
                reply,
            } => {
                let _ = reply.send(self.sound(user_id, kind));
            }
            DbCmd::CreateChannel {
                name,
                music,
                ephemeral,
                reply,
            } => {
                let _ = reply.send(self.create_channel(&name, music, ephemeral));
            }
            DbCmd::UpdateChannel {
                channel_id,
                name,
                music,
                ephemeral,
                reply,
            } => {
                let _ =
                    reply.send(self.update_channel(channel_id, name.as_deref(), music, ephemeral));
            }
            DbCmd::DeleteChannel { channel_id, reply } => {
                let _ = reply.send(self.delete_channel(channel_id));
            }
        }
    }
}

fn hash_password(password: &str) -> Result<String, Error> {
    use rand_core::OsRng;
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| Error::Hash(e.to_string()))?
        .to_string();
    Ok(hash)
}

fn verify_password(password: &str, hash: &str) -> Result<bool, Error> {
    let parsed = PasswordHash::new(hash).map_err(|e| Error::Hash(e.to_string()))?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

// ---- db actor (6c) ----

/// One request to the actor thread. Every variant carries its reply
/// oneshot.
pub enum DbCmd {
    VerifyUser {
        username: String,
        password: String,
        reply: oneshot::Sender<Result<Option<UserInfo>, Error>>,
    },
    VerifyToken {
        token: String,
        reply: oneshot::Sender<Result<Option<UserInfo>, Error>>,
    },
    VerifyPasswordForUser {
        user_id: u32,
        password: String,
        reply: oneshot::Sender<Result<bool, Error>>,
    },
    CreateSession {
        user_id: u32,
        reply: oneshot::Sender<Result<String, Error>>,
    },
    ListChannels {
        reply: oneshot::Sender<Result<Vec<ChannelRow>, Error>>,
    },
    ChannelExists {
        channel_id: u64,
        reply: oneshot::Sender<Result<bool, Error>>,
    },
    InsertMessage {
        channel_id: u64,
        user_id: u32,
        text: String,
        reply: oneshot::Sender<Result<(u64, u64, String), Error>>,
    },
    FetchHistory {
        channel_id: u64,
        limit: u32,
        before_message_id: u64,
        reply: oneshot::Sender<Result<Vec<MessageRow>, Error>>,
    },
    SetMessagePinned {
        message_id: u64,
        pinned: bool,
        reply: oneshot::Sender<Result<Option<MessageRow>, Error>>,
    },
    PurgeExpiredMessages {
        reply: oneshot::Sender<Result<u64, Error>>,
    },
    PurgeStaleSessions {
        reply: oneshot::Sender<Result<(), Error>>,
    },
    OrphanFiles {
        reply: oneshot::Sender<Result<Vec<u64>, Error>>,
    },
    DeleteMessage {
        message_id: u64,
        reply: oneshot::Sender<Result<bool, Error>>,
    },
    InsertFileMessage {
        channel_id: u64,
        user_id: u32,
        text: String,
        name: String,
        mime: String,
        size: u64,
        reply: oneshot::Sender<Result<(u64, u64, u64), Error>>,
    },
    File {
        file_id: u64,
        reply: oneshot::Sender<Result<Option<FileRow>, Error>>,
    },
    SoundVersions {
        user_id: u32,
        reply: oneshot::Sender<Result<(u64, u64, u64), Error>>,
    },
    SetSound {
        user_id: u32,
        kind: u32,
        bytes: Option<Vec<u8>>,
        mime: String,
        reply: oneshot::Sender<Result<u64, Error>>,
    },
    Sound {
        user_id: u32,
        kind: u32,
        reply: oneshot::Sender<Result<Option<SoundRow>, Error>>,
    },
    ListUsers {
        reply: oneshot::Sender<Result<Vec<ManagedUserRow>, Error>>,
    },
    GetUser {
        user_id: u32,
        reply: oneshot::Sender<Result<Option<ManagedUserRow>, Error>>,
    },
    Avatar {
        user_id: u32,
        reply: oneshot::Sender<Result<Option<AvatarRow>, Error>>,
    },
    SetAvatar {
        user_id: u32,
        bytes: Option<Vec<u8>>,
        mime: String,
        reply: oneshot::Sender<Result<u64, Error>>,
    },
    CreateUser {
        username: String,
        password: String,
        role: UserRole,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    UpdateUser {
        user_id: u32,
        username: Option<String>,
        password: Option<String>,
        role: Option<UserRole>,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    DeleteUser {
        user_id: u32,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    CreateChannel {
        name: String,
        music: bool,
        ephemeral: bool,
        reply: oneshot::Sender<Result<u64, Error>>,
    },
    UpdateChannel {
        channel_id: u64,
        name: Option<String>,
        music: Option<bool>,
        ephemeral: Option<bool>,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    DeleteChannel {
        channel_id: u64,
        reply: oneshot::Sender<Result<(), Error>>,
    },
}

fn gone() -> Error {
    Error::Internal("db actor is gone".into())
}

/// Cloneable handle to the db actor thread.
#[derive(Clone)]
pub struct DbHandle {
    tx: mpsc::Sender<DbCmd>,
}

impl DbHandle {
    /// Start the actor on its own OS thread; the Connection moves in.
    /// The thread exits when the last handle drops.
    pub fn spawn(db: Db) -> Self {
        // Bounded: Argon2 verifies are deliberately slow, so an unbounded
        // queue could grow without limit under a login flood. Callers wait
        // for capacity instead of allocating memory for every request.
        let (tx, mut rx) = mpsc::channel::<DbCmd>(1024);
        std::thread::Builder::new()
            .name("parley-db".to_string())
            .spawn(move || {
                let mut db = db;
                while let Some(cmd) = rx.blocking_recv() {
                    db.dispatch(cmd);
                }
            })
            .expect("failed to spawn db actor thread");
        Self { tx }
    }

    pub async fn verify_user(
        &self,
        username: &str,
        password: &str,
    ) -> Result<Option<UserInfo>, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::VerifyUser {
                username: username.to_string(),
                password: password.to_string(),
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn verify_token(&self, token: &str) -> Result<Option<UserInfo>, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::VerifyToken {
                token: token.to_string(),
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn verify_password_for_user(
        &self,
        user_id: u32,
        password: &str,
    ) -> Result<bool, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::VerifyPasswordForUser {
                user_id,
                password: password.to_string(),
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn create_session(&self, user_id: u32) -> Result<String, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::CreateSession { user_id, reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn list_channels(&self) -> Result<Vec<ChannelRow>, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::ListChannels { reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn channel_exists(&self, channel_id: u64) -> Result<bool, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::ChannelExists { channel_id, reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn insert_message(
        &self,
        channel_id: u64,
        user_id: u32,
        text: &str,
    ) -> Result<(u64, u64, String), Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::InsertMessage {
                channel_id,
                user_id,
                text: text.to_string(),
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn fetch_history(
        &self,
        channel_id: u64,
        limit: u32,
        before_message_id: u64,
    ) -> Result<Vec<MessageRow>, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::FetchHistory {
                channel_id,
                limit,
                before_message_id,
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn list_users(&self) -> Result<Vec<ManagedUserRow>, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::ListUsers { reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn get_user(&self, user_id: u32) -> Result<Option<ManagedUserRow>, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::GetUser { user_id, reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn avatar(&self, user_id: u32) -> Result<Option<AvatarRow>, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::Avatar { user_id, reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn set_avatar(
        &self,
        user_id: u32,
        bytes: Option<&[u8]>,
        mime: &str,
    ) -> Result<u64, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::SetAvatar {
                user_id,
                bytes: bytes.map(|b| b.to_vec()),
                mime: mime.to_string(),
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn create_user_with_role(
        &self,
        username: &str,
        password: &str,
        role: UserRole,
    ) -> Result<(), Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::CreateUser {
                username: username.to_string(),
                password: password.to_string(),
                role,
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn update_user(
        &self,
        user_id: u32,
        username: Option<&str>,
        password: Option<&str>,
        role: Option<UserRole>,
    ) -> Result<(), Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::UpdateUser {
                user_id,
                username: username.map(str::to_string),
                password: password.map(str::to_string),
                role,
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn delete_user(&self, user_id: u32) -> Result<(), Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::DeleteUser { user_id, reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn create_channel(
        &self,
        name: &str,
        music: bool,
        ephemeral: bool,
    ) -> Result<u64, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::CreateChannel {
                name: name.to_string(),
                music,
                ephemeral,
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn update_channel(
        &self,
        channel_id: u64,
        name: Option<&str>,
        music: Option<bool>,
        ephemeral: Option<bool>,
    ) -> Result<(), Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::UpdateChannel {
                channel_id,
                name: name.map(str::to_string),
                music,
                ephemeral,
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn set_message_pinned(
        &self,
        message_id: u64,
        pinned: bool,
    ) -> Result<Option<MessageRow>, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::SetMessagePinned {
                message_id,
                pinned,
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn purge_expired_messages(&self) -> Result<u64, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::PurgeExpiredMessages { reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn purge_stale_sessions(&self) -> Result<(), Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::PurgeStaleSessions { reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn orphan_files(&self) -> Result<Vec<u64>, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::OrphanFiles { reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn delete_message(&self, message_id: u64) -> Result<bool, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::DeleteMessage { message_id, reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn insert_file_message(
        &self,
        channel_id: u64,
        user_id: u32,
        text: &str,
        name: &str,
        mime: &str,
        size: u64,
    ) -> Result<(u64, u64, u64), Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::InsertFileMessage {
                channel_id,
                user_id,
                text: text.to_string(),
                name: name.to_string(),
                mime: mime.to_string(),
                size,
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn file(&self, file_id: u64) -> Result<Option<FileRow>, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::File { file_id, reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn sound_versions(&self, user_id: u32) -> Result<(u64, u64, u64), Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::SoundVersions { user_id, reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn set_sound(
        &self,
        user_id: u32,
        kind: u32,
        bytes: Option<&[u8]>,
        mime: &str,
    ) -> Result<u64, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::SetSound {
                user_id,
                kind,
                bytes: bytes.map(|b| b.to_vec()),
                mime: mime.to_string(),
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn sound(&self, user_id: u32, kind: u32) -> Result<Option<SoundRow>, Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::Sound {
                user_id,
                kind,
                reply,
            })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub async fn delete_channel(&self, channel_id: u64) -> Result<(), Error> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DbCmd::DeleteChannel { channel_id, reply })
            .await
            .map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn general_is_seeded_once_not_resurrected() {
        let dir = std::env::temp_dir().join(format!("parley-db-seed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("parley.db");

        {
            let db = Db::open(&path).unwrap();
            assert!(
                db.list_channels().unwrap().iter().any(|c| c.0 == 1),
                "a new database seeds general"
            );
            db.delete_channel(1).unwrap();
        }
        {
            let db = Db::open(&path).unwrap();
            assert!(
                !db.list_channels().unwrap().iter().any(|c| c.0 == 1),
                "reopening must not resurrect a deleted channel"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn database_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("parley-db-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("parley.db");
        let db = Db::open(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "password hashes and tokens must not be group/world readable"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn age_message(db: &Db, message_id: u64, age_ms: u64) {
        db.conn
            .execute(
                "UPDATE messages SET timestamp_ms = ?1 WHERE id = ?2",
                rusqlite::params![(now_ms().saturating_sub(age_ms)) as i64, message_id as i64],
            )
            .unwrap();
    }

    #[test]
    fn ephemeral_chat_expires_but_pins_and_opt_outs_survive() {
        let dir = std::env::temp_dir().join(format!("parley-db-ephemeral-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("parley.db")).unwrap();
        db.create_user_with_role("alice", "password", UserRole::User)
            .unwrap();

        let temp = db.create_channel("temp", false, true).unwrap();
        let keep_alive = db.create_channel("forever", false, false).unwrap();
        let (old, ..) = db.insert_message(temp, 1, "gone tomorrow").unwrap();
        let (pinned, ..) = db.insert_message(temp, 1, "keep me").unwrap();
        let (forever, ..) = db.insert_message(keep_alive, 1, "not ephemeral").unwrap();
        age_message(&db, old, EPHEMERAL_TTL_MS + 60_000);
        age_message(&db, pinned, EPHEMERAL_TTL_MS + 60_000);
        age_message(&db, forever, EPHEMERAL_TTL_MS + 60_000);
        assert!(db.set_message_pinned(pinned, true).unwrap().is_some());

        // Read-time filtering hides the expired row immediately, before
        // any sweep runs.
        let visible = db.fetch_history(temp, 100, 0).unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, pinned);
        assert!(visible[0].pinned);

        assert_eq!(db.purge_expired_messages().unwrap(), 1);
        assert_eq!(db.fetch_history(temp, 100, 0).unwrap().len(), 1);
        assert_eq!(
            db.fetch_history(keep_alive, 100, 0).unwrap().len(),
            1,
            "an ephemeral opt-out keeps its history"
        );

        let channels = db.list_channels().unwrap();
        assert!(channels.iter().find(|c| c.0 == temp).unwrap().3);
        assert!(!channels.iter().find(|c| c.0 == keep_alive).unwrap().3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleted_user_messages_stay_readable_and_pinnable() {
        let dir = std::env::temp_dir().join(format!("parley-db-deleted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("parley.db")).unwrap();
        db.create_user_with_role("alice", "password", UserRole::User)
            .unwrap();
        let channel = db.create_channel("chat", false, false).unwrap();
        let (id, ..) = db.insert_message(channel, 1, "kept forever").unwrap();
        db.delete_user(1).unwrap();

        let history = db.fetch_history(channel, 10, 0).unwrap();
        assert_eq!(history.len(), 1, "chat rows survive account deletion");
        assert_eq!(history[0].id, id);
        assert_eq!(history[0].username, "");
        let pinned = db
            .set_message_pinned(id, true)
            .unwrap()
            .expect("pin update returns the row");
        assert!(pinned.pinned);
        assert_eq!(pinned.username, "");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sound_revision_is_monotonic_across_removal() {
        let dir = std::env::temp_dir().join(format!("parley-db-sound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("parley.db")).unwrap();
        db.create_user_with_role("alice", "password", UserRole::User)
            .unwrap();
        assert_eq!(db.set_sound(1, 1, Some(b"one"), "audio/mpeg").unwrap(), 1);
        assert_eq!(db.set_sound(1, 1, Some(b"two"), "audio/mpeg").unwrap(), 2);
        assert_eq!(db.set_sound(1, 1, None, "").unwrap(), 0);
        assert_eq!(db.sound_versions(1).unwrap().0, 0);
        assert!(db.sound(1, 1).unwrap().is_none());
        // Re-upload after a removal must not reuse version 1 or 2: an
        // offline client may still hold that cached copy.
        assert_eq!(db.set_sound(1, 1, Some(b"three"), "audio/mpeg").unwrap(), 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_tokens_are_rejected_before_purge() {
        let dir = std::env::temp_dir().join(format!("parley-db-token-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("parley.db")).unwrap();
        db.create_user_with_role("alice", "password", UserRole::User)
            .unwrap();
        let token = db.create_session(1).unwrap();
        assert!(db.verify_session_token(&token).unwrap().is_some());
        db.conn
            .execute(
                "UPDATE sessions SET created_at = datetime('now', '-31 days')",
                [],
            )
            .unwrap();
        assert!(db.verify_session_token(&token).unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn account_input_validation_and_password_lookup() {
        let dir = std::env::temp_dir().join(format!("parley-db-valid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("parley.db")).unwrap();
        assert!(db.create_user("", "password", false).is_err());
        assert!(db.create_user(&"a".repeat(33), "password", false).is_err());
        assert!(db.create_user("alice", "", false).is_err());
        assert!(db.create_user("alice", &"p".repeat(257), false).is_err());
        db.create_user("alice", "secret", false).unwrap();
        assert!(db.verify_password_for_user(1, "secret").unwrap());
        assert!(!db.verify_password_for_user(1, "wrong").unwrap());
        assert!(!db.verify_password_for_user(99, "secret").unwrap());
        assert!(db.update_user(1, None, Some(""), None).is_err());
        assert!(
            db.update_user(1, None, Some(&"p".repeat(257)), None)
                .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
