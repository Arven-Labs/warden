use std::path::Path;

use warden_core::memory::Vault;

use crate::arweave::ArweaveClient;
use crate::bundle;
use crate::diff::sha256_hex;
use crate::manifest::{SyncDirection, SyncManifest, SyncSecrets};
use crate::oauth;
use crate::push::RECENT_TXS_TO_SCAN;
use crate::syncignore::SyncIgnore;

#[derive(Debug)]
pub struct PullOutcome {
    pub tx_id: Option<String>,
    pub files_written: usize,
    pub files_deleted: usize,
    /// Entries the remote snapshot carried but this device's own `.syncignore` (P75) excluded —
    /// never written, never deleted.
    pub files_ignored: usize,
    pub config_updated: bool,
    /// MCP OAuth logins written or removed (P54).
    pub oauth_files: usize,
    /// File names of those logins (`<server>.json`), so a host can reconnect the MCP servers they belong to.
    pub oauth_logins: Vec<String>,
    pub warnings: Vec<String>,
}

impl PullOutcome {
    /// Whether whoever built an orchestrator before this pull should rebuild it: a new `config.toml`, or an MCP OAuth login
    /// that arrived (P54). Same rule as `SyncReport::needs_reload` in `warden-bootstrap`, for the pulls a person starts by hand.
    pub fn needs_reload(&self) -> bool {
        self.config_updated || !self.oauth_logins.is_empty()
    }

    fn up_to_date(tx_id: Option<String>, warning: &str) -> Self {
        Self { tx_id, files_written: 0, files_deleted: 0, files_ignored: 0, config_updated: false, oauth_files: 0, oauth_logins: Vec::new(), warnings: vec![warning.to_string()] }
    }
}

/// Fetches the latest snapshot published under `manifest.owner_address` (if any newer than what
/// we already applied) and writes it onto `vault`/`config_path`. Returns the updated manifest for
/// the caller to persist — this crate never assumes where the manifest file lives.
pub async fn pull(
    arweave: &ArweaveClient,
    vault: &Vault,
    config_path: &Path,
    secrets: &SyncSecrets,
    manifest: SyncManifest,
) -> anyhow::Result<(PullOutcome, SyncManifest)> {
    pull_with_oauth(arweave, vault, config_path, None, secrets, manifest).await
}

/// `pull` that also writes the MCP OAuth logins of the snapshot into `oauth_dir` (P54).
pub async fn pull_with_oauth(
    arweave: &ArweaveClient,
    vault: &Vault,
    config_path: &Path,
    oauth_dir: Option<&Path>,
    secrets: &SyncSecrets,
    manifest: SyncManifest,
) -> anyhow::Result<(PullOutcome, SyncManifest)> {
    let Some(owner) = manifest.owner_address.clone() else {
        anyhow::bail!(
            "not paired yet — pair with a device that has already synced, or push once from this device first"
        );
    };

    // The same wallet also pins things that are not snapshots (a skill package, P160), so the newest tx is not always one
    // (P175c): walk the latest publications newest first, look past what does not open with this key, and stop at the tx
    // this device already applied (nothing newer than it).
    let recent = arweave.recent_txs_by_owner(&owner, RECENT_TXS_TO_SCAN).await?;
    if recent.is_empty() {
        return Ok((PullOutcome::up_to_date(None, "nenhum snapshot foi publicado ainda"), manifest));
    }

    let mut found = None;
    for candidate in recent {
        if manifest.last_tx_id.as_deref() == Some(candidate.as_str()) {
            return Ok((PullOutcome::up_to_date(Some(candidate), "already up to date"), manifest));
        }
        let blob = arweave.fetch_tx_data(&candidate).await?;
        if let Ok(decoded) = bundle::decrypt_bundle(&blob, &secrets.vault_key) {
            found = Some((candidate, decoded));
            break;
        }
    }
    let Some((tx_id, decoded_bundle)) = found else {
        anyhow::bail!("none of the last {RECENT_TXS_TO_SCAN} publications of this wallet is a snapshot this device can read");
    };

    if decoded_bundle.manifest_counter <= manifest.manifest_counter {
        // Same counter, other tx (the early return above already handled the same tx): two devices Sent from the same point
        // (P-14). Say so, instead of the "older" message that hides it.
        let warning = if decoded_bundle.manifest_counter == manifest.manifest_counter {
            "the remote snapshot diverged from this device's: both are at the same counter but are different snapshots — ignored so as not to overwrite local state"
        } else {
            "the remote snapshot looks older than (or the same as) the one already applied — ignored so as not to overwrite a newer local state"
        }
        .to_string();
        return Ok((PullOutcome::up_to_date(Some(tx_id), &warning), manifest));
    }

    let ignore = SyncIgnore::load(vault)?;
    let mut warnings = Vec::new();
    for relative in decoded_bundle.vault_files.keys().chain(decoded_bundle.deleted_vault_files.iter()) {
        if ignore.matches(relative) {
            continue;
        }
        let current_hash = std::fs::read(vault.root().join(relative)).ok().map(|bytes| sha256_hex(&bytes));
        let known_hash = manifest.vault_files.get(relative).cloned();
        if current_hash != known_hash {
            warnings.push(format!("local change to {relative} was overwritten by the pull"));
        }
    }
    if decoded_bundle.config_toml.is_some() || decoded_bundle.config_deleted {
        let current_hash = std::fs::read(config_path).ok().map(|bytes| sha256_hex(&bytes));
        if current_hash != manifest.config_hash {
            warnings.push("local change to config.toml was overwritten by the pull".to_string());
        }
    }

    warnings.extend(oauth::overwrite_warnings(&decoded_bundle, oauth_dir, &manifest));

    let report = bundle::apply_bundle(&decoded_bundle, vault, config_path)?;
    let oauth_logins = oauth::apply(&decoded_bundle, oauth_dir)?;
    let new_manifest = bundle::fold_into_manifest(manifest, &decoded_bundle, tx_id.clone(), SyncDirection::Pull)?;

    let outcome = PullOutcome {
        tx_id: Some(tx_id),
        files_written: report.files_written,
        files_deleted: report.files_deleted,
        files_ignored: report.files_ignored,
        config_updated: report.config_updated,
        oauth_files: oauth_logins.len(),
        oauth_logins,
        warnings,
    };
    Ok((outcome, new_manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::Path as AxumPath;
    use axum::routing::{get, post};
    use axum::Router;

    #[test]
    fn a_pull_needs_a_reload_for_a_new_config_or_a_login_and_for_nothing_else() {
        let mut outcome = PullOutcome::up_to_date(None, "nothing new");
        assert!(!outcome.needs_reload());
        outcome.files_written = 3;
        assert!(!outcome.needs_reload(), "notes alone do not change what the orchestrator holds");
        outcome.config_updated = true;
        assert!(outcome.needs_reload());
        outcome.config_updated = false;
        outcome.oauth_logins = vec!["slack.json".to_string()];
        assert!(outcome.needs_reload(), "a login alone is enough");
    }

    fn temp_vault(suffix: &str) -> Vault {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "warden-sync-pull-test-{suffix}-{}-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        Vault::new(dir)
    }

    /// A tiny fake Arweave gateway: `/graphql` always answers "latest tx is FAKE_TX_ID" for any
    /// owner query, `/FAKE_TX_ID` serves whatever encrypted bytes the test configured.
    async fn spawn_fake_gateway(blob: Vec<u8>) -> String {
        let router = Router::new()
            .route(
                "/graphql",
                post(|| async {
                    axum::Json(serde_json::json!({
                        "data": { "transactions": { "edges": [ { "node": { "id": "FAKE_TX_ID" } } ] } }
                    }))
                }),
            )
            .route(
                "/{tx_id}",
                get(move |AxumPath(_tx_id): AxumPath<String>| {
                    let blob = blob.clone();
                    async move { blob }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn pull_without_pairing_errors_clearly() {
        let vault = temp_vault("unpaired");
        let secrets = crate::manifest::generate_secrets();
        let manifest = SyncManifest::default();
        let arweave = ArweaveClient::new("http://127.0.0.1:1/graphql", "http://127.0.0.1:1");
        let config_path = std::env::temp_dir().join("warden-sync-pull-test-no-config.toml");

        let err = pull(&arweave, &vault, &config_path, &secrets, manifest).await.unwrap_err();
        assert!(err.to_string().contains("not paired"));
    }

    #[tokio::test]
    async fn pull_applies_a_newer_bundle_and_updates_the_manifest() {
        let secrets = crate::manifest::generate_secrets();
        let source = temp_vault("pull-source");
        source.write("notes/todo.md", "buy milk").unwrap();
        let diff = crate::diff::diff_vault(&source, &SyncManifest::default()).unwrap();
        let sync_bundle = bundle::build_bundle(&source, None, &diff, 1, &secrets.device_id).unwrap();
        let encrypted = bundle::encrypt_bundle(&sync_bundle, &secrets.vault_key).unwrap();

        let base_url = spawn_fake_gateway(encrypted).await;
        let arweave = ArweaveClient::new(format!("{base_url}/graphql"), base_url);

        let manifest = SyncManifest { owner_address: Some("wallet-abc".to_string()), ..Default::default() };

        let dest = temp_vault("pull-dest");
        let config_path = std::env::temp_dir().join("warden-sync-pull-test-config.toml");

        let (outcome, new_manifest) = pull(&arweave, &dest, &config_path, &secrets, manifest).await.unwrap();
        assert_eq!(outcome.files_written, 1);
        assert_eq!(outcome.tx_id.as_deref(), Some("FAKE_TX_ID"));
        assert_eq!(dest.read("notes/todo.md").unwrap(), "buy milk");
        assert_eq!(new_manifest.last_tx_id.as_deref(), Some("FAKE_TX_ID"));
        assert_eq!(new_manifest.last_sync_direction, Some(SyncDirection::Pull));
    }

    #[tokio::test]
    async fn pull_skips_entries_matching_the_destination_syncignore() {
        let secrets = crate::manifest::generate_secrets();
        let source = temp_vault("pull-syncignore-source");
        // Source has no `.syncignore` of its own — both files are in its bundle.
        source.write("notes/todo.md", "buy milk").unwrap();
        source.write("secret.md", "shh").unwrap();
        let diff = crate::diff::diff_vault(&source, &SyncManifest::default()).unwrap();
        let sync_bundle = bundle::build_bundle(&source, None, &diff, 1, &secrets.device_id).unwrap();
        let encrypted = bundle::encrypt_bundle(&sync_bundle, &secrets.vault_key).unwrap();

        let base_url = spawn_fake_gateway(encrypted).await;
        let arweave = ArweaveClient::new(format!("{base_url}/graphql"), base_url);

        let manifest = SyncManifest { owner_address: Some("wallet-abc".to_string()), ..Default::default() };

        let dest = temp_vault("pull-syncignore-dest");
        dest.write(".syncignore", "secret.md\n").unwrap();
        let config_path = std::env::temp_dir().join("warden-sync-pull-test-syncignore-config.toml");

        let (outcome, _) = pull(&arweave, &dest, &config_path, &secrets, manifest).await.unwrap();
        assert_eq!(outcome.files_written, 1);
        assert_eq!(outcome.files_ignored, 1);
        assert_eq!(dest.read("notes/todo.md").unwrap(), "buy milk");
        assert!(!dest.root().join("secret.md").exists());
        assert!(outcome.warnings.is_empty());
    }

    #[tokio::test]
    async fn pull_is_a_no_op_when_already_up_to_date() {
        let secrets = crate::manifest::generate_secrets();
        let source = temp_vault("noop-source");
        let diff = crate::diff::diff_vault(&source, &SyncManifest::default()).unwrap();
        let sync_bundle = bundle::build_bundle(&source, None, &diff, 1, &secrets.device_id).unwrap();
        let encrypted = bundle::encrypt_bundle(&sync_bundle, &secrets.vault_key).unwrap();

        let base_url = spawn_fake_gateway(encrypted).await;
        let arweave = ArweaveClient::new(format!("{base_url}/graphql"), base_url);

        let manifest = SyncManifest {
            owner_address: Some("wallet-abc".to_string()),
            last_tx_id: Some("FAKE_TX_ID".to_string()),
            ..Default::default()
        };

        let dest = temp_vault("noop-dest");
        let config_path = std::env::temp_dir().join("warden-sync-pull-test-noop-config.toml");

        let (outcome, _) = pull(&arweave, &dest, &config_path, &secrets, manifest).await.unwrap();
        assert_eq!(outcome.files_written, 0);
        assert!(outcome.warnings.iter().any(|w| w.contains("up to date")));
    }
}
