//! Tauri commands backing the "Skills" screen (P16) — list/create/edit/delete the skills stored
//! under `skills/` in the vault (`warden_core::skill`), plus a "describe it and the AI drafts it"
//! command. Split out of `lib.rs` the same way `vault_cmds.rs` is. Skills live in the vault, not
//! `config.toml`, so nothing here touches `save_settings`.
//!
//! Attached files (P72 d) have their own commands rather than riding on `SkillPayload`: they only
//! exist for a saved skill, and keeping them out of the payload leaves the list cheap (no file
//! contents) and lets the edit form save the skill without touching its attachments.

use serde::{Deserialize, Serialize};
use tauri::State;
use warden_bootstrap::curator::{self, ArweaveClient, HttpsFetcher};
use warden_bootstrap::skill_package;
use warden_bootstrap::{build_model_for, default_config_path, load_config_from_path};
use warden_core::skill::package::MAX_PACKAGE_BYTES;
use warden_core::skill::{catalog, Skill, SkillStore};
use warden_server_protocol::protocol::CuratorEntryDto;
use warden_sync::publish;

use crate::AppState;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SkillPayload {
    name: String,
    description: String,
    body: String,
    /// Agent ids the skill is restricted to (P72 c); empty = every agent. `default` so a caller
    /// that predates the field (or the mobile-style payload without it) still deserializes.
    #[serde(default)]
    agents: Vec<String>,
    /// P104: a suggestion the assistant made (not yet accepted). Saving the form sends none of these back,
    /// which is what accepts it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    proposed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proposed_at: Option<i64>,
    /// P115: the suggestion is a change to this existing skill (display only; the store keeps what is on disk).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revises: Option<String>,
}

impl From<Skill> for SkillPayload {
    fn from(skill: Skill) -> Self {
        Self { name: skill.name, description: skill.description, body: skill.body, agents: skill.agents, proposed: skill.proposed, source: skill.source, proposed_at: skill.proposed_at, revises: skill.revises }
    }
}

impl From<SkillPayload> for Skill {
    fn from(payload: SkillPayload) -> Self {
        let proposed = payload.proposed;
        Self {
            name: payload.name.trim().to_string(),
            description: payload.description,
            body: payload.body,
            agents: payload.agents,
            proposed,
            source: payload.source.filter(|_| proposed),
            proposed_at: payload.proposed_at.filter(|_| proposed),
            revises: None,
        }
    }
}

fn store(state: &State<'_, AppState>) -> Result<SkillStore, String> {
    let orchestrator = { state.orchestrator.lock().unwrap().clone() }?;
    Ok(SkillStore::new(orchestrator.vault().clone()))
}

/// `overwrite: false` is "create" (refuses a name already taken, so the New form can't silently
/// replace another skill); `true` is "edit" (the frontend locks the name field then).
fn save_inner(store: &SkillStore, skill: Skill, overwrite: bool) -> Result<(), String> {
    skill.validate().map_err(|e| format!("{e:#}"))?;
    if !overwrite && store.exists(&skill.name) {
        return Err(format!("a skill named '{}' already exists", skill.name));
    }
    store.save(&skill).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn list_skills(state: State<'_, AppState>) -> Result<Vec<SkillPayload>, String> {
    Ok(store(&state)?.list().into_iter().map(Into::into).collect())
}

#[tauri::command]
pub fn save_skill(state: State<'_, AppState>, skill: SkillPayload, overwrite: bool) -> Result<(), String> {
    save_inner(&store(&state)?, skill.into(), overwrite)
}

#[tauri::command]
pub fn delete_skill(state: State<'_, AppState>, name: String) -> Result<(), String> {
    store(&state)?.delete(&name).map_err(|e| format!("{e:#}"))
}

/// One skill of the built-in gallery (P140) and where it stands in this vault: `notInstalled`, `installed` or `modified`.
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSkillPayload {
    name: String,
    description: String,
    body: String,
    status: &'static str,
}

fn catalog_of(store: &SkillStore) -> Vec<CatalogSkillPayload> {
    catalog::entries()
        .iter()
        .map(|entry| CatalogSkillPayload {
            name: entry.name.clone(),
            description: entry.description.clone(),
            body: entry.body.clone(),
            status: catalog::status(store, entry).as_str(),
        })
        .collect()
}

#[tauri::command]
pub fn list_skill_catalog(state: State<'_, AppState>) -> Result<Vec<CatalogSkillPayload>, String> {
    Ok(catalog_of(&store(&state)?))
}

/// Installs a skill of the gallery; a skill of that name that differs is only replaced with `overwrite`.
#[tauri::command]
pub fn install_catalog_skill(state: State<'_, AppState>, name: String, overwrite: bool) -> Result<(), String> {
    catalog::install(&store(&state)?, &name, overwrite).map_err(|e| format!("{e:#}"))
}

/// A skill packed into the text of a `*.warden-skill.json` file (P160). `attachments_skipped`: the skill has attached files, and
/// they are not in the package.
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExportedPackage {
    content: String,
    attachments_skipped: bool,
}

/// What a skill package says it holds, checked but not installed (P160). `finding` is why its text looks unsafe, if it does.
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PackagePreviewPayload {
    id: String,
    version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    author: Option<String>,
    license: String,
    name: String,
    description: String,
    body: String,
    hash: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    finding: Option<String>,
    /// `trusted`, `unknown` or `unsigned`, against the keys in `[[trusted_publishers]]` of this computer's config.
    signature: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    signer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signer_name: Option<String>,
}

/// The keys whose skill packages this computer's owner trusts (`[[trusted_publishers]]` in its own config, P160): the usable ones, the
/// same a preview measures against.
#[tauri::command]
pub fn list_trusted_publishers() -> Result<Vec<skill_package::TrustedPublisher>, String> {
    let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    let config = load_config_from_path(&path, false).map_err(|e| format!("{e:#}"))?;
    Ok(skill_package::usable_publishers(&config.trusted_publishers))
}

/// Replaces that whole list once it checks out (a bad key refuses the lot) and returns what was saved. Trusting a key only changes the
/// label a package preview shows, so it needs no more than the computer's own config, which this app already owns.
#[tauri::command]
pub fn save_trusted_publishers(publishers: Vec<skill_package::TrustedPublisher>) -> Result<Vec<skill_package::TrustedPublisher>, String> {
    let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    skill_package::set_trusted_publishers(&path, &publishers)
}

/// The curators this computer's owner takes skill packages from (`[[curators]]` in its own config, P160): the usable ones.
#[tauri::command]
pub fn list_curators() -> Result<Vec<curator::Curator>, String> {
    let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    let config = load_config_from_path(&path, false).map_err(|e| format!("{e:#}"))?;
    Ok(curator::usable_curators(&config.curators))
}

/// Replaces that whole list once it checks out and returns what was saved. Like the trusted keys, it only needs this computer's own
/// config, which this app already owns; nothing a curator lists is installed without the person reading it.
#[tauri::command]
pub fn save_curators(curators: Vec<curator::Curator>) -> Result<Vec<curator::Curator>, String> {
    let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    curator::set_curators(&path, &curators)
}

/// A curator's index as the screen shows it: what it lists, with the ones the curator took back marked.
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CuratorIndexPayload {
    curator: String,
    name: String,
    sequence: u64,
    entries: Vec<CuratorEntryDto>,
}

/// The curator called `name` and the file that remembers their newest index, from this computer's config.
fn find_curator(name: &str) -> Result<(curator::Curator, std::path::PathBuf), String> {
    let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
    let config = load_config_from_path(&path, false).map_err(|e| format!("{e:#}"))?;
    let found = curator::usable_curators(&config.curators).into_iter().find(|c| c.name.eq_ignore_ascii_case(name.trim())).ok_or_else(|| format!("there is no curator called '{}'", name.trim()))?;
    Ok((found, curator::seen_path(&path)))
}

/// Reads the signed index of a curator, from `https://` or `ar://`. A curator on this machine or this network is not reached: the
/// address checks of `HttpsFetcher` stay on, since this app has no way to say otherwise.
#[tauri::command]
pub async fn fetch_curator_index(state: State<'_, AppState>, curator: String) -> Result<CuratorIndexPayload, String> {
    let store = store(&state)?;
    let (found, seen_file) = find_curator(&curator)?;
    let index = curator::read_index_remembering(&HttpsFetcher::default(), &ArweaveClient::new_default(), &found, &seen_file).await?;
    Ok(CuratorIndexPayload { curator: found.name, name: index.name.clone(), sequence: index.sequence, entries: warden_server::curators::entry_dtos(&index, &store) })
}

/// The text of one package a curator lists, for the screen to preview like a file. The index is read again, so a package the curator
/// took back a moment ago is refused, and what comes back is checked against the hash the index gave.
#[tauri::command]
pub async fn fetch_curator_package(curator: String, hash: String) -> Result<String, String> {
    let (found, seen_file) = find_curator(&curator)?;
    let fetcher = HttpsFetcher::default();
    let arweave = ArweaveClient::new_default();
    let index = curator::read_index_remembering(&fetcher, &arweave, &found, &seen_file).await?;
    let entry = index.entry_by_hash(&hash).ok_or("that package is not in the curator's index")?;
    curator::fetch_indexed_package(&fetcher, &arweave, &index, entry).await
}

#[tauri::command]
pub fn export_skill_package(state: State<'_, AppState>, name: String, version: String, author: Option<String>, license: String) -> Result<ExportedPackage, String> {
    let (content, attachments_skipped) = skill_package::export_skill_package(&store(&state)?, &name, &version, author.as_deref(), &license)?;
    Ok(ExportedPackage { content, attachments_skipped })
}

/// A package after the owner's key signed it (P160): the text to write or publish, and the key that signed it.
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SignedPackage {
    pub content: String,
    pub signer: String,
}

/// Signs the exported text with the key file picked on this computer. The key never leaves it: for a hub's skill, the hub exported the
/// text and the signature is made here.
#[tauri::command]
pub fn sign_skill_package(content: String, key_path: String) -> Result<SignedPackage, String> {
    let (content, signer) = skill_package::sign_package_text(&content, std::path::Path::new(&key_path))?;
    Ok(SignedPackage { content, signer })
}

/// Makes a new signing key at the path picked in the Save dialog (a key file is never overwritten) and returns its public key.
#[tauri::command]
pub fn create_signing_key(path: String) -> Result<String, String> {
    skill_package::create_signing_key(std::path::Path::new(&path))
}

/// The public key of the signing key file at `path`, so the screen can say whose signature it will make.
#[tauri::command]
pub fn signing_key_public(path: String) -> Result<String, String> {
    skill_package::signing_key_public(std::path::Path::new(&path))
}

#[tauri::command]
pub fn preview_skill_package(state: State<'_, AppState>, content: String) -> Result<PackagePreviewPayload, String> {
    // The keys this computer's owner trusts; a config that cannot be read just means none are, never a failed preview.
    let trusted = default_config_path().and_then(|path| load_config_from_path(&path, false).ok()).map(|config| config.trusted_publishers).unwrap_or_default();
    let p = skill_package::preview_skill_package(&store(&state)?, &content, &trusted)?;
    Ok(PackagePreviewPayload {
        signature: p.signature.state,
        signer: p.signature.signer,
        signer_name: p.signature.signer_name,
        id: p.id,
        version: p.version,
        author: p.author,
        license: p.license,
        name: p.name,
        description: p.description,
        body: p.body,
        hash: p.hash,
        status: p.status,
        finding: p.finding,
    })
}

/// Installs a skill package; a skill of that name that differs is only replaced with `overwrite`, and text that looks unsafe
/// only with `allow_flagged`.
#[tauri::command]
pub fn install_skill_package(state: State<'_, AppState>, content: String, overwrite: bool, allow_flagged: bool) -> Result<(), String> {
    skill_package::install_skill_package(&store(&state)?, &content, overwrite, allow_flagged)
}

/// Downloads the skill package published at an Arweave address (`ar://<id>`, P160); the screen then previews it as it would a
/// file. For a hub, `hubSkills.fetchPackage` asks the hub, which downloads it there.
#[tauri::command]
pub async fn fetch_skill_package(address: String) -> Result<String, String> {
    skill_package::fetch_skill_package(&address).await
}

/// Reads a package file picked in the Import dialog. Refuses what is bigger than a package can be, before reading it.
#[tauri::command]
pub fn read_skill_package_file(path: String) -> Result<String, String> {
    let size = std::fs::metadata(&path).map_err(|e| format!("{e:#}"))?.len();
    if size > MAX_PACKAGE_BYTES as u64 {
        return Err(format!("This file is {} KiB; a skill package is at most {} KiB", size.div_ceil(1024), MAX_PACKAGE_BYTES / 1024));
    }
    std::fs::read_to_string(&path).map_err(|e| format!("{e:#}"))
}

/// Writes a package to the path picked in the Export dialog.
#[tauri::command]
pub fn write_skill_package_file(path: String, content: String) -> Result<(), String> {
    if content.len() > MAX_PACKAGE_BYTES {
        return Err(format!("A skill package is at most {} KiB", MAX_PACKAGE_BYTES / 1024));
    }
    std::fs::write(&path, content).map_err(|e| format!("{e:#}"))
}

/// The QR to scan with the TruthID app, and the package's hash so the screen can say what is being published (P160).
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PublishBeginPayload {
    qr_svg: String,
    hash: String,
}

/// Step 1 of Publish: checks the package, builds the QR for the TruthID app and keeps the pending pin in `AppState` for
/// `skill_publish_await`. Showing the QR and waiting for the phone are separate calls so the screen can draw the QR before the
/// (human-paced) wait begins, like Sync. The phone is looked for on this computer's network, so this runs here, not on a hub.
#[tauri::command]
pub fn skill_publish_begin(state: State<'_, AppState>, content: String) -> Result<PublishBeginPayload, String> {
    let begin = publish::begin_publish(&content).map_err(|e| format!("{e:#}"))?;
    let qr_json = begin.pending.qr_payload_json().map_err(|e| format!("{e:#}"))?;
    let qr_svg = crate::qr::render_qr_svg(&qr_json)?;
    let hash = begin.hash.clone();
    *state.pending_publish.lock().unwrap() = Some(begin);
    Ok(PublishBeginPayload { qr_svg, hash })
}

/// What a successful publish gives back: the Arweave transaction id (the package is at `ar://<txId>`).
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PublishResultPayload {
    tx_id: String,
}

/// Step 2 of Publish: waits for the TruthID phone to pin the package prepared by `skill_publish_begin`.
#[tauri::command]
pub async fn skill_publish_await(state: State<'_, AppState>) -> Result<PublishResultPayload, String> {
    let begin = state.pending_publish.lock().unwrap().take().ok_or_else(|| "No publish in progress: start one first".to_string())?;
    let outcome = publish::run_publish(begin).await.map_err(|e| format!("{e:#}"))?;
    Ok(PublishResultPayload { tx_id: outcome.tx_id })
}

#[tauri::command]
pub fn list_skill_files(state: State<'_, AppState>, name: String) -> Result<Vec<String>, String> {
    store(&state)?.list_files(&name).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn read_skill_attachment(state: State<'_, AppState>, name: String, file: String) -> Result<String, String> {
    store(&state)?.read_file(&name, &file).map_err(|e| format!("{e:#}"))
}

/// Creates or replaces an attachment; the store enforces the name, size and count limits.
#[tauri::command]
pub fn save_skill_attachment(
    state: State<'_, AppState>,
    name: String,
    file: String,
    content: String,
) -> Result<(), String> {
    store(&state)?.save_file(&name, file.trim(), &content).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn delete_skill_attachment(state: State<'_, AppState>, name: String, file: String) -> Result<(), String> {
    store(&state)?.delete_file(&name, &file).map_err(|e| format!("{e:#}"))
}

/// Asks the model to draft a skill from `prompt` and returns it *unsaved* — the frontend loads it
/// into the form for review. Uses the provider the user picked (`provider_id`, `null` = the active
/// one), same convention as `send_message`.
#[tauri::command]
pub async fn generate_skill_draft(
    state: State<'_, AppState>,
    prompt: String,
    provider_id: Option<String>,
) -> Result<SkillPayload, String> {
    let orchestrator = { state.orchestrator.lock().unwrap().clone() }?;
    let model = match provider_id {
        Some(id) => {
            let path = default_config_path().ok_or_else(|| "could not determine the OS config directory".to_string())?;
            let config = load_config_from_path(&path, false).map_err(|e| format!("{e:#}"))?;
            build_model_for(&config, &id, None).map_err(|e| format!("{e:#}"))?
        }
        None => orchestrator.model().clone(),
    };
    let skill =
        warden_bootstrap::skill_gen::generate_skill_draft(model.as_ref(), &prompt).await.map_err(|e| format!("{e:#}"))?;
    Ok(skill.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use warden_core::memory::Vault;

    fn temp_store() -> SkillStore {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        SkillStore::new(Arc::new(Vault::new(std::env::temp_dir().join(format!(
            "warden-desktop-skills-test-{}-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        )))))
    }

    fn skill(name: &str) -> Skill {
        Skill { name: name.into(), description: "d".into(), body: "b".into(), agents: Vec::new(), proposed: false, source: None, proposed_at: None, revises: None }
    }

    #[test]
    fn agents_survive_the_payload_roundtrip_and_default_to_empty() {
        let restricted = Skill { agents: vec!["writer".into()], ..skill("x") };
        let payload: SkillPayload = restricted.clone().into();
        assert_eq!(Skill::from(payload), restricted);

        let legacy: SkillPayload = serde_json::from_str(r#"{"name":"x","description":"d","body":"b"}"#).unwrap();
        assert!(legacy.agents.is_empty());
    }

    #[test]
    fn create_refuses_an_existing_name_but_edit_overwrites_it() {
        let store = temp_store();
        save_inner(&store, skill("x"), false).unwrap();

        let err = save_inner(&store, skill("x"), false).unwrap_err();
        assert!(err.contains("already exists"));

        let edited = Skill { body: "new".into(), ..skill("x") };
        save_inner(&store, edited, true).unwrap();
        assert_eq!(store.get("x").unwrap().body, "new");
    }

    #[test]
    fn save_rejects_an_invalid_skill_before_touching_disk() {
        let store = temp_store();
        assert!(save_inner(&store, skill("../escape"), false).is_err());
        assert!(save_inner(&store, Skill { body: " ".into(), ..skill("ok") }, false).is_err());
        assert!(store.list().is_empty());
    }

    #[test]
    fn payload_serializes_camel_case_and_trims_the_name() {
        let json = serde_json::to_value(SkillPayload::from(skill("x"))).unwrap();
        assert_eq!(json, serde_json::json!({ "name": "x", "description": "d", "body": "b", "agents": [] }));

        let parsed: SkillPayload = serde_json::from_value(json).unwrap();
        let padded = SkillPayload { name: "  x  ".into(), ..parsed };
        assert_eq!(Skill::from(padded).name, "x");
    }
}
