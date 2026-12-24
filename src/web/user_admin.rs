//! SysAdmin maintenance of the user list (APP_EMAIL_ALLOWLIST): who may sign in with
//! allowlist sign-in, and everyone's role. The file is read on every request, so saved
//! changes apply at once.
use super::*;
use crate::auth::{parse_allowlist, AllowedUser, Role, ALLOWLIST_LIMIT};
use crate::storage::AppError;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    /// The version the edit started from, so concurrent edits are not overwritten.
    version: String,
    /// Edited in the list: saved as formatted JSON.
    #[serde(default)]
    users: Option<Vec<AllowedUser>>,
    /// Edited as JSON: saved as written, once it passes the checks.
    #[serde(default)]
    text: Option<String>,
}

fn configured() -> Option<PathBuf> {
    std::env::var_os("APP_EMAIL_ALLOWLIST")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

fn version(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

async fn read(path: &Path) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path)
        .await
        .with_context(|| format!("Cannot read the user list {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(ALLOWLIST_LIMIT as u64 + 1).read_to_end(&mut bytes).await?;
    Ok(bytes)
}

/// What the User Admin popup shows. A file that fails the checks (edited by hand) is still
/// shown as text, with the problem, so it can be repaired.
fn view(path: &Path, bytes: &[u8], me: &str, listed_only: bool) -> Value {
    let (users, problem) = match parse_allowlist(bytes) {
        Ok(users) => (Some(users), None),
        Err(error) => (None, Some(error.to_string())),
    };
    json!({
        "available": true,
        "mode": std::env::var("APP_AUTH_MODE").unwrap_or_else(|_| "entra".into()),
        "path": path.display().to_string(),
        "version": version(bytes),
        "text": String::from_utf8_lossy(bytes),
        "users": users,
        "problem": problem,
        "me": me,
        "listedOnly": listed_only,
    })
}

/// Replaces the file in one step, so requests never read a half-written list. The previous
/// version is kept next to it as `<name>.bak`.
async fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let name = path
        .file_name()
        .context("The user list path has no file name")?
        .to_string_lossy()
        .into_owned();
    let temporary = path.with_file_name(format!(".{name}.{}.tmp", crate::storage::id()));
    let backup = path.with_file_name(format!("{name}.bak"));
    let result = async {
        use tokio::io::AsyncWriteExt;
        tokio::fs::copy(path, &backup).await?;
        let mut file = tokio::fs::File::create(&temporary).await?;
        file.write_all(bytes).await?;
        file.sync_all().await?;
        drop(file);
        let permissions = tokio::fs::metadata(path).await?.permissions();
        tokio::fs::set_permissions(&temporary, permissions).await?;
        tokio::fs::rename(&temporary, path).await
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temporary).await;
    }
    result.map_err(|e| anyhow::anyhow!("Cannot write the user list {}: {e}", path.display()))
}

pub(super) async fn route(request: Request<Incoming>, state: WebState) -> Result<Response<BoxBody>> {
    let me = state.user.as_ref().context("Not signed in")?.clone();
    let email = me.email.trim().to_lowercase();
    let listed_only = state.inner.auth.proxy.as_ref().is_some_and(|p| p.listed_only);
    let Some(path) = configured() else {
        anyhow::ensure!(
            request.method() == Method::GET,
            "No user list is configured. Set APP_EMAIL_ALLOWLIST to its file."
        );
        return json_response(StatusCode::OK, &json!({"available": false}));
    };
    if request.method() == Method::GET {
        return json_response(StatusCode::OK, &view(&path, &read(&path).await?, &email, listed_only));
    }
    anyhow::ensure!(request.method() == Method::POST, "Unknown administrator operation");
    let save: Save = shared::body(request).await?;
    let (view, count) = save_list(&path, &email, save, listed_only).await?;
    tracing::info!(admin = %me.id, users = count, "User list saved");
    json_response(StatusCode::OK, &view)
}

/// Saves an edit by the SysAdmin `email`; returns the new view and the number of users.
async fn save_list(path: &Path, email: &str, save: Save, listed_only: bool) -> Result<(Value, usize)> {
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    let current = read(path).await?;
    if version(&current) != save.version {
        return Err(AppError::Conflict(
            "The user list was changed by someone else in the meantime. Reload it and repeat your changes."
                .into(),
        )
        .into());
    }
    let (users, bytes) = match (save.users, save.text) {
        (Some(users), None) => {
            let users = parse_allowlist(&serde_json::to_vec(&users)?)?;
            let mut text = serde_json::to_string_pretty(&users)?;
            text.push('\n');
            (users, text.into_bytes())
        }
        (None, Some(text)) => (parse_allowlist(text.as_bytes())?, text.into_bytes()),
        _ => anyhow::bail!("Send either the list of users or the JSON text"),
    };
    anyhow::ensure!(
        users.iter().any(|user| user.email == email && user.role == Role::SysAdmin),
        "You cannot remove yourself or your own SysAdmin role. Keep {email} as SysAdmin, or ask another SysAdmin to make this change."
    );
    replace(path, &bytes).await?;
    Ok((view(path, &bytes, email, listed_only), users.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(version: &str, users: Option<Value>, text: Option<&str>) -> Save {
        Save {
            version: version.into(),
            users: users.map(|u| serde_json::from_value(u).unwrap()),
            text: text.map(Into::into),
        }
    }

    #[tokio::test]
    async fn the_user_list_is_saved_checked_and_kept_consistent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("allowed-users.json");
        let original = r#"[{"email":"admin@example.invalid","name":"Admin","role":"SysAdmin"}]"#;
        std::fs::write(&path, original)?;
        let me = "admin@example.invalid";
        let first = view(&path, original.as_bytes(), me, false);
        assert_eq!(first["users"][0]["role"], "SysAdmin");
        assert!(first["problem"].is_null());

        // A list edit is normalized and written as formatted JSON; the old file is kept.
        let users = json!([
            {"email":"admin@example.invalid","name":"Admin","role":"SysAdmin"},
            {"email":" Bob@Example.invalid ","name":" Bob ","role":"User"},
            {"email":"carol@example.invalid","name":"Carol","role":"Read Only User"}
        ]);
        let (saved, count) = save_list(&path, me, edit(first["version"].as_str().unwrap(), Some(users), None), false).await?;
        assert_eq!(count, 3);
        let written = std::fs::read_to_string(&path)?;
        assert!(written.contains("\"email\": \"bob@example.invalid\",\n    \"name\": \"Bob\"\n  }"), "{written}");
        assert!(written.contains(r#""role": "Read Only User""#));
        assert_eq!(std::fs::read_to_string(dir.path().join("allowed-users.json.bak"))?, original);
        assert_eq!(saved["text"], written);

        // An edit based on an older version is refused, the file stays unchanged.
        let stale = save_list(&path, me, edit(first["version"].as_str().unwrap(), None, Some("[]")), false).await;
        assert!(matches!(stale.unwrap_err().downcast::<AppError>(), Ok(AppError::Conflict(_))));
        assert_eq!(std::fs::read_to_string(&path)?, written);

        // Invalid lists and lists without the saving SysAdmin are refused.
        let version = saved["version"].as_str().unwrap().to_owned();
        for (text, message) in [
            ("not json", "Invalid email allowlist JSON"),
            (r#"[{"email":"admin@example.invalid","name":"A","role":"SysAdmin"},{"email":"x","name":"X"}]"#, "Entry 2"),
            (r#"[{"email":"admin@example.invalid","name":"A","role":"SysAdmin"},{"email":"ADMIN@example.invalid","name":"B"}]"#, "listed more than once"),
            (r#"[{"email":"admin@example.invalid","name":"A","role":"SysAdmin","team":"x"}]"#, "unknown field"),
            (r#"[{"email":"admin@example.invalid","name":"A","role":"Boss"}]"#, "unknown variant"),
            (r#"[{"email":"admin@example.invalid","name":"A"}]"#, "own SysAdmin role"),
            (r#"[{"email":"other@example.invalid","name":"O","role":"SysAdmin"}]"#, "remove yourself"),
        ] {
            let error = save_list(&path, me, edit(&version, None, Some(text)), false).await.unwrap_err();
            assert!(error.to_string().contains(message), "{text}: {error}");
        }
        assert_eq!(std::fs::read_to_string(&path)?, written);
        assert!(std::fs::read_dir(dir.path())?.all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));

        // JSON text is saved as written.
        let text = "[\n  {\"email\": \"admin@example.invalid\", \"name\": \"Admin\", \"role\": \"SysAdmin\"}\n]\n";
        save_list(&path, me, edit(&version, None, Some(text)), false).await?;
        assert_eq!(std::fs::read_to_string(&path)?, text);

        // A file broken by hand is still shown, as text with the problem.
        let broken = view(&path, br#"[{"email":"x"}]"#, me, false);
        assert!(broken["users"].is_null());
        assert!(broken["problem"].as_str().unwrap().contains("missing field `name`"));
        assert_eq!(broken["text"], r#"[{"email":"x"}]"#);
        Ok(())
    }
}
