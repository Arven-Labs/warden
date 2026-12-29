//! The workspace's members (P84) from a client: the web's People screen and `warden-server users`
//! do the same things. Every change asks for the pairing key again, with the same 1 s wait and the
//! same per-hub lock as a settings save. A provisional password is generated here and shown once,
//! in the reply; only its hash is written.
//!
//! `ChangePassword` is the member's own: checked against their current password instead of the key.

use std::path::{Path, PathBuf};

use warden_bootstrap::member_crypto::{self, MemberKey};
use warden_bootstrap::recovery::RecoveryPolicy;
use warden_bootstrap::users::{
    ack_recovery_notices, add_user, create_invite, redeem_invite, unlink_truthid, TruthIdLink, change_password_with, enable_encryption, generate_temp_password, open_key, recover_member, regenerate_recovery_code, remove_space, remove_user, rename_user,
    reset_password, restore_user, save_space, set_learning_opt_out, set_recovery_policy, set_user_learning_provider, set_user_models, set_user_org_access, set_user_tools, set_user_workdirs, spaces_for, sync_recovery_policy, user_conversations_dir, workspace_policy, NodeFolder, SpaceConfig,
};
use warden_bootstrap::{load_config_from_path, save_config_locked, update_config, ConfigLock, FileConfig};
use warden_server_protocol::protocol::{RemovedUserDto, SpaceDto};
use warden_server_protocol::ServerMessage;

use crate::api_keys::ApiKeyStore;
use crate::device_registry::PairingStore;
use crate::people::{unix_now, user_info};
use crate::settings::{keys_match, SettingsHost, WRONG_KEY_DELAY};

fn user_error(request_id: u64, message: String, auth_rejected: bool) -> ServerMessage {
    ServerMessage::UserError { request_id, message, auth_rejected }
}

const NO_SETTINGS: &str = "this hub has no settings file, so it has no people besides its owner";

fn list(settings: &dyn SettingsHost, request_id: u64, temp_password: Option<String>, invite_code: Option<String>) -> anyhow::Result<ServerMessage> {
    let config = load_config_from_path(&settings.config_path(), false)?;
    let policy = workspace_policy(&config);
    Ok(ServerMessage::UserList {
        request_id,
        users: config.users.iter().map(|u| user_info(u, &config.agents, policy)).collect(),
        temp_password,
        invite_code,
        recovery_policy: policy.as_str().to_string(),
        removed: config.removed_users.iter().map(|u| RemovedUserDto { id: u.id.clone(), name: u.name.clone() }).collect(),
    })
}

/// Answers `ListUsers` (the root's connection only — `people::member_refusal` stops a member first).
pub fn handle_list_users(settings: Option<&dyn SettingsHost>, request_id: u64) -> ServerMessage {
    match settings {
        Some(settings) => list(settings, request_id, None, None).unwrap_or_else(|err| user_error(request_id, format!("{err:#}"), false)),
        None => user_error(request_id, NO_SETTINGS.to_string(), false),
    }
}

/// What `SaveUser`/`ResetPassword`/`RemoveUser` asks for.
pub enum UserChange {
    Create { id: String, name: String },
    Rename { id: String, name: String },
    ResetPassword { id: String },
    Remove { id: String },
    /// Fatia 2: the tools they may use; `None` is the safe default.
    SetTools { id: String, tools: Option<Vec<String>> },
    /// P115: the model the assistant's learning uses for them; `None` is the workspace's.
    SetLearningProvider { id: String, provider: Option<String> },
    /// P102: the folders they may work in, on the hub's machine and on nodes.
    SetWorkdirs { id: String, workdirs: Vec<String>, node_workdirs: Vec<NodeFolder> },
    /// P120: what they do with the organization of the agents (`none`, `view` or `edit`).
    SetOrgAccess { id: String, access: String },
    /// P100: the providers and combos they may give their own agents.
    SetModels { id: String, models: Vec<String> },
    /// Fatia 4: brings back a removed member whose encrypted data was kept.
    Restore { id: String },
    /// Fatia 5: an invite to link a TruthID, shown once.
    Invite { id: String },
    /// Fatia 5: unties a member's TruthID and cancels an open invite.
    UnlinkTruthId { id: String },
    /// Fatia 4 parte B: the owner opens a member's data with the workspace's recovery key.
    Recover { id: String, recovery_key: String, code: Option<String> },
}

/// Answers a change with the updated `UserList` — carrying the provisional password after a create
/// or a reset. Removing a member also revokes every device and Warden API key of theirs (closing
/// their connections) and takes their own agents along.
#[allow(clippy::too_many_arguments)]
pub async fn handle_user_change(
    settings: Option<&dyn SettingsHost>,
    pairing: &PairingStore,
    api_keys: Option<&ApiKeyStore>,
    lock: &tokio::sync::Mutex<()>,
    auth_key: &str,
    request_id: u64,
    pairing_key: &str,
    dirs: Option<DataDirs<'_>>,
    change: UserChange,
) -> ServerMessage {
    let Some(settings) = settings else { return user_error(request_id, NO_SETTINGS.to_string(), false) };
    let _serialized = lock.lock().await;
    if !keys_match(pairing_key, auth_key) {
        tokio::time::sleep(WRONG_KEY_DELAY).await;
        return user_error(request_id, "wrong pairing key".to_string(), true);
    }
    let config_path = settings.config_path();
    let result = (|| -> anyhow::Result<(Option<String>, Option<String>)> {
        let (temp, invite, removed) = update_config(&config_path, false, |config| {
            let mut temp = None;
            let mut invite = None;
            let mut removed = None;
            match change {
                UserChange::Create { id, name } => {
                    let password = generate_temp_password();
                    add_user(config, &id, &name, &password)?;
                    temp = Some(password);
                }
                UserChange::Rename { id, name } => rename_user(config, &id, &name)?,
                UserChange::ResetPassword { id } => {
                    let password = generate_temp_password();
                    reset_password(config, &id, &password)?;
                    temp = Some(password);
                }
                UserChange::Remove { id } => {
                    remove_user(config, &id)?;
                    removed = Some(id);
                }
                UserChange::SetTools { id, tools } => set_user_tools(config, &id, tools)?,
                UserChange::SetLearningProvider { id, provider } => set_user_learning_provider(config, &id, provider)?,
                UserChange::SetWorkdirs { id, workdirs, node_workdirs } => set_user_workdirs(config, &id, workdirs, node_workdirs)?,
                UserChange::SetOrgAccess { id, access } => set_user_org_access(config, &id, &access)?,
                UserChange::SetModels { id, models } => set_user_models(config, &id, models)?,
                UserChange::Restore { id } => restore_user(config, &id)?,
                UserChange::Invite { id } => invite = Some(create_invite(config, &id, unix_now())?),
                UserChange::UnlinkTruthId { id } => unlink_truthid(config, &id)?,
                UserChange::Recover { id, recovery_key, code } => {
                    let recovered = recover_member(config, &id, &recovery_key, code.as_deref())?;
                    tracing::warn!(member = %id, policy = recovered.kind.as_str(), "the owner recovered a member");
                    temp = Some(recovered.temp_password);
                }
            }
            Ok((temp, invite, removed))
        })?;
        if let Some(id) = removed {
            if let Some(dirs) = dirs {
                dirs.lock(&id);
            }
            pairing.revoke_user_devices(&id)?;
            if let Some(keys) = api_keys {
                keys.revoke_user_keys(&id)?;
            }
        }
        Ok((temp, invite))
    })();
    match result.and_then(|(temp, invite)| list(settings, request_id, temp, invite)) {
        Ok(reply) => reply,
        Err(err) => user_error(request_id, format!("{err:#}"), false),
    }
}

/// Where the hub keeps people's data, to open a member's (P84 slice 4).
#[derive(Clone, Copy)]
pub struct DataDirs<'a> {
    /// Every member's folder (`warden_bootstrap::users::default_users_dir`).
    pub users_dir: &'a Path,
    /// Every person's conversations.
    pub conversations_root: &'a Path,
}

impl DataDirs<'_> {
    fn of(&self, id: &str) -> (PathBuf, PathBuf) {
        (self.users_dir.join(id), user_conversations_dir(self.conversations_root, id))
    }

    /// The hub forgets a member's key: a person that was taken out of the workspace.
    fn lock(&self, id: &str) {
        let (user_dir, conversations) = self.of(id);
        member_crypto::lock(&[&user_dir, &conversations]);
    }

    /// Puts a member's key to use: encrypts what they have on disk the first time (or after a run
    /// cut short), and from then on holds the key so their vault and conversations open.
    async fn use_key(&self, id: &str, key: MemberKey) -> anyhow::Result<()> {
        let (user_dir, conversations) = self.of(id);
        tokio::task::spawn_blocking(move || member_crypto::open_member_data(&user_dir, &conversations, &key))
            .await
            .map_err(|err| anyhow::anyhow!("the encryption of their data was interrupted: {err}"))?
    }
}

/// What `open_member_key` found or created on `config`.
struct OpenedKey {
    key: MemberKey,
    new_code: Option<String>,
    /// `config` changed and has to be saved.
    changed: bool,
    /// The key was already saved in `config`; not created now by `enable_encryption`.
    existed: bool,
}

/// Opens (or turns on) the member's key on `config`. `changed` says whether the config changed and has to be saved;
/// `existed` says whether the key was already saved there (instead of created now by `enable_encryption`). A client
/// that can't show the recovery code leaves a member without a key as they are.
fn open_member_key(config: &mut FileConfig, id: &str, password: &str, can_show_code: bool) -> anyhow::Result<Option<OpenedKey>> {
    let user = config.users.iter().find(|u| u.id == id).ok_or_else(|| anyhow::anyhow!("no user named '{id}'"))?;
    match open_key(user, password)? {
        Some(key) => {
            // The workspace's recovery policy may have changed since their data last followed it: with
            // the key open, bring it in step (a weaker policy waits for their yes, `AcceptRecoveryPolicy`).
            let before = user.key.clone();
            let outcome = sync_recovery_policy(config, id, &key, false, can_show_code)?;
            let changed = config.users.iter().find(|u| u.id == id).map(|u| &u.key) != Some(&before);
            Ok(Some(OpenedKey { key, new_code: outcome.new_code, changed, existed: true }))
        }
        // A client that can't show the code they'd have to keep leaves the data as it is.
        None if !can_show_code => Ok(None),
        None => match enable_encryption(config, id, password)? {
            Some((key, code)) => Ok(Some(OpenedKey { key, new_code: Some(code), changed: true, existed: false })),
            None => Ok(None),
        },
    }
}

/// The key `password` opens for `id` on the config at `config_path` as it is now, if any. Used after the settings
/// lock couldn't be taken at sign-in, so a password reset, a removed member or a key waiting for the recovery code
/// made while this waited isn't ignored (P236).
fn still_opened_key(config_path: &Path, id: &str, password: &str) -> anyhow::Result<Option<MemberKey>> {
    let config = load_config_from_path(config_path, false)?;
    Ok(config.users.iter().find(|u| u.id == id).map(|u| open_key(u, password)).transpose()?.flatten())
}

/// Opens the key for a sign-in at `config_path`, returning it with the recovery code to show (if any).
/// A key that was already saved still opens the vault when the settings lock is unavailable or the
/// recovery-policy sync can't be written (P236): the policy stays for the next sign-in and no new
/// recovery code is shown, since it wasn't saved. If the lock isn't taken, the file is read again and
/// the saved key only opens the vault if `open_key` still opens it there (a reset, removal or needed
/// recovery code closes it). A key created now by `enable_encryption` is only used — and its code
/// only shown — once it has been saved; otherwise the sign-in goes on closed.
fn open_key_at_sign_in(config_path: &Path, id: &str, password: &str, can_show_code: bool) -> anyhow::Result<Option<(MemberKey, Option<String>)>> {
    // A sign-in that changes nothing (the common case) doesn't need the settings lock (P236).
    let mut config = load_config_from_path(config_path, false)?;
    let Some(opened) = open_member_key(&mut config, id, password, can_show_code)? else { return Ok(None) };
    if !opened.changed {
        return Ok(Some((opened.key, opened.new_code)));
    }
    // Something is to be saved: read it again and change it with the settings lock held, so another
    // writer's change isn't overwritten by the read from before the wait (P236).
    let config_lock = match ConfigLock::acquire(config_path) {
        Ok(config_lock) => config_lock,
        Err(err) if opened.existed || !opened.existed => {
            // The lock wasn't taken: re-read the file so a change another writer made while this waited (a password
            // reset, the key removed, a recovery code now required) is respected. The saved key only opens the vault
            // if `still_opened_key` finds it still opens the file as it is when read (P236).
            let Some(key) = still_opened_key(config_path, id, password)? else { return Ok(None) };
            tracing::warn!(member = %id, "couldn't take the settings lock at sign-in; opening the vault with the saved key and applying the recovery policy next time: {err:#}");
            return Ok(Some((key, None)));
        }
        Err(err) => return Err(err),
    };
    let mut config = load_config_from_path(config_path, false)?;
    match open_member_key(&mut config, id, password, can_show_code)? {
        None => Ok(None),
        Some(second) => {
            if second.changed {
                if let Err(err) = save_config_locked(&config_lock, &config) {
                    if second.existed {
                        tracing::warn!(member = %id, "couldn't save the recovery policy at sign-in; opening the vault with the saved key and applying it next time: {err:#}");
                        return Ok(Some((second.key, None)));
                    }
                    return Err(err);
                }
            }
            Ok(Some((second.key, second.new_code)))
        }
    }
}

/// Signing in with the password is the one moment the hub can open a member's key, so it does it
/// here, before the connection gets a vault: it opens the key (and holds it), or — for a member
/// from before slice 4 who's on their own password — creates one and encrypts what they have.
/// Returns the recovery code when that turned encryption on: shown to them once. `Ok(None)` when
/// there's nothing to open (no key yet, or the owner reset the password and the recovery code has
/// to open it first).
pub async fn open_member_data_at_sign_in(
    settings: Option<&dyn SettingsHost>,
    lock: &tokio::sync::Mutex<()>,
    dirs: DataDirs<'_>,
    id: &str,
    password: &str,
    can_show_code: bool,
) -> anyhow::Result<Option<String>> {
    let Some(settings) = settings else { return Ok(None) };
    let config_path = settings.config_path();
    let opened = {
        let _serialized = lock.lock().await;
        open_key_at_sign_in(&config_path, id, password, can_show_code)?
    };
    let Some((key, new_code)) = opened else { return Ok(None) };
    dirs.use_key(id, key).await?;
    Ok(new_code)
}

/// Answers a member's `ChangePassword`. A wrong current password waits like a wrong key does. It's
/// also where a new member's data key is born (from their own password, if `can_show_code`: the
/// client can show the recovery code that comes with it), and where an owner's reset is undone with
/// the recovery code.
#[allow(clippy::too_many_arguments)]
pub async fn handle_change_password(
    settings: Option<&dyn SettingsHost>,
    lock: &tokio::sync::Mutex<()>,
    dirs: Option<DataDirs<'_>>,
    user: &str,
    request_id: u64,
    old: &str,
    new: &str,
    recovery_code: Option<&str>,
    can_show_code: bool,
) -> ServerMessage {
    let Some(settings) = settings else { return user_error(request_id, NO_SETTINGS.to_string(), false) };
    let _serialized = lock.lock().await;
    let config_path = settings.config_path();
    let result = update_config(&config_path, false, |config| change_password_with(config, user, old, new, recovery_code, can_show_code));
    match result {
        Ok(change) => {
            if let (Some(key), Some(dirs)) = (change.key, dirs) {
                // The password is changed either way; if this fails, the next sign-in finishes it.
                if let Err(err) = dirs.use_key(user, key).await {
                    return user_error(request_id, format!("your password changed, but your data couldn't be encrypted yet: {err:#} — sign in again to finish"), false);
                }
            }
            ServerMessage::PasswordChanged { request_id, recovery_code: change.new_recovery_code }
        }
        Err(err) => {
            let message = format!("{err:#}");
            let wrong = message.contains("current password is wrong");
            if wrong {
                tokio::time::sleep(WRONG_KEY_DELAY).await;
            }
            user_error(request_id, message, wrong)
        }
    }
}

/// Answers a member's `RegenerateRecoveryCode`: a new code, shown once, and the old one stops
/// working. A wrong password waits like it does anywhere else.
pub async fn handle_regenerate_recovery_code(settings: Option<&dyn SettingsHost>, lock: &tokio::sync::Mutex<()>, user: &str, request_id: u64, password: &str) -> ServerMessage {
    let Some(settings) = settings else { return user_error(request_id, NO_SETTINGS.to_string(), false) };
    let _serialized = lock.lock().await;
    let config_path = settings.config_path();
    let result = update_config(&config_path, false, |config| regenerate_recovery_code(config, user, password));
    match result {
        Ok(code) => ServerMessage::RecoveryCode { request_id, code },
        Err(err) => {
            let message = format!("{err:#}");
            let wrong = message.contains("current password is wrong");
            if wrong {
                tokio::time::sleep(WRONG_KEY_DELAY).await;
            }
            user_error(request_id, message, wrong)
        }
    }
}

/// Writes the TruthID link into the config file (P84 slice 5).
fn redeem_invite_into(config_path: &Path, code: &str, link: TruthIdLink) -> anyhow::Result<()> {
    update_config(config_path, false, |config| {
        redeem_invite(config, code, link, unix_now())?;
        Ok(())
    })
}

/// Answers `RedeemInvite` (P84 slice 5): the member, already signed in, links the TruthID `username`
/// with the owner's invite `code`, which has to be theirs. The registry on Base is asked first, with
/// no lock held, since that's a network call; then the invite is checked and used under the lock.
/// Linking proves nothing about who controls that TruthID — signing in with it will (a later slice).
pub async fn handle_redeem_invite(settings: Option<&dyn SettingsHost>, lock: &tokio::sync::Mutex<()>, user: &str, request_id: u64, code: &str, username: &str) -> ServerMessage {
    let Some(settings) = settings else { return user_error(request_id, NO_SETTINGS.to_string(), false) };
    let config_path = settings.config_path();
    let result = async {
        let username = username.trim().trim_start_matches('@').to_string();
        anyhow::ensure!(!username.is_empty(), "say your TruthID username");
        let config = load_config_from_path(&config_path, false)?;
        // Checked before the network call, so a stranger's guess costs the owner nothing.
        let invited = warden_bootstrap::users::check_invite(&config.users, code, unix_now())?;
        anyhow::ensure!(invited.id == user, "that invite is for someone else");
        let rpc_url = config.truthid_rpc_url.clone().unwrap_or_else(|| config.truthid_network.default_rpc_url().to_string());
        let identity = warden_truthid::identity::resolve_identity(&rpc_url, config.truthid_network, &username)
            .await?
            .ok_or_else(|| anyhow::anyhow!("there's no TruthID named '{username}'"))?;
        let _serialized = lock.lock().await;
        let link = TruthIdLink { username: identity.username.clone(), identity_id: identity.id, linked_at: unix_now() };
        redeem_invite_into(&config_path, code, link)?;
        Ok(identity.username)
    }
    .await;
    match result {
        Ok(username) => ServerMessage::TruthIdLinked { request_id, username },
        Err(err) => user_error(request_id, format!("{err:#}"), false),
    }
}

/// Answers the member's yes to the workspace's recovery policy (`AcceptRecoveryPolicy`), after a change
/// to a weaker one waited for it. Their password opens their key, so it's checked like any other: a
/// wrong one waits. Entering or leaving `consent` makes a new recovery code, shown once — from a client
/// that can show it (`can_show_code`).
pub async fn handle_accept_recovery_policy(settings: Option<&dyn SettingsHost>, lock: &tokio::sync::Mutex<()>, user: &str, request_id: u64, password: &str, can_show_code: bool) -> ServerMessage {
    let Some(settings) = settings else { return user_error(request_id, NO_SETTINGS.to_string(), false) };
    let _serialized = lock.lock().await;
    let config_path = settings.config_path();
    let result = update_config(&config_path, false, |config| {
        let found = config.users.iter().find(|u| u.id == user).ok_or_else(|| anyhow::anyhow!("no user named '{user}'"))?;
        let key = open_key(found, password)?.ok_or_else(|| anyhow::anyhow!("your data isn't encrypted with a key of yours that opens with your password right now"))?;
        let outcome = sync_recovery_policy(config, user, &key, true, can_show_code)?;
        anyhow::ensure!(!outcome.pending, "this change makes a new recovery code, which this app can't show — sign in on the web to accept it");
        Ok(outcome.new_code)
    });
    match result {
        Ok(recovery_code) => ServerMessage::RecoveryPolicyAccepted { request_id, recovery_code },
        Err(err) => {
            let message = format!("{err:#}");
            let wrong = message.contains("password doesn't open");
            if wrong {
                tokio::time::sleep(WRONG_KEY_DELAY).await;
            }
            user_error(request_id, message, wrong)
        }
    }
}

/// Answers `AckRecoveryNotices`: the member has seen the recoveries the owner made.
pub async fn handle_ack_recovery_notices(settings: Option<&dyn SettingsHost>, lock: &tokio::sync::Mutex<()>, user: &str, request_id: u64) -> ServerMessage {
    let Some(settings) = settings else { return user_error(request_id, NO_SETTINGS.to_string(), false) };
    let _serialized = lock.lock().await;
    let config_path = settings.config_path();
    let result = update_config(&config_path, false, |config| {
        ack_recovery_notices(config, user)?;
        Ok(())
    });
    match result {
        Ok(()) => ServerMessage::RecoveryNoticesAcked { request_id },
        Err(err) => user_error(request_id, format!("{err:#}"), false),
    }
}

/// Answers `SetLearning`: a member's own choice about the assistant learning from their conversations.
pub async fn handle_set_learning(settings: Option<&dyn SettingsHost>, lock: &tokio::sync::Mutex<()>, user: &str, request_id: u64, enabled: bool) -> ServerMessage {
    let Some(settings) = settings else { return user_error(request_id, NO_SETTINGS.to_string(), false) };
    let _serialized = lock.lock().await;
    let config_path = settings.config_path();
    let result = update_config(&config_path, false, |config| {
        set_learning_opt_out(config, user, !enabled)?;
        Ok(())
    });
    match result {
        Ok(()) => ServerMessage::LearningSet { request_id },
        Err(err) => user_error(request_id, format!("{err:#}"), false),
    }
}

/// Answers `SetRecoveryPolicy` (the owner's): the pairing key is checked like every people change. A
/// policy that needs the owner's recovery key makes one if there is none, and hands back its private
/// half once. Members' data follows at their next sign-in.
pub async fn handle_set_recovery_policy(
    settings: Option<&dyn SettingsHost>,
    lock: &tokio::sync::Mutex<()>,
    auth_key: &str,
    request_id: u64,
    pairing_key: &str,
    policy: &str,
    new_key: bool,
) -> ServerMessage {
    let Some(settings) = settings else { return user_error(request_id, NO_SETTINGS.to_string(), false) };
    let _serialized = lock.lock().await;
    if !keys_match(pairing_key, auth_key) {
        tokio::time::sleep(WRONG_KEY_DELAY).await;
        return user_error(request_id, "wrong pairing key".to_string(), true);
    }
    let policy = match RecoveryPolicy::parse(policy) {
        Ok(policy) => policy,
        Err(err) => return user_error(request_id, format!("{err:#}"), false),
    };
    let config_path = settings.config_path();
    let result = update_config(&config_path, false, |config| Ok((policy, set_recovery_policy(config, policy, new_key))));
    match result {
        Ok((policy, secret)) => ServerMessage::RecoveryPolicy { request_id, policy: policy.as_str().to_string(), secret },
        Err(err) => user_error(request_id, format!("{err:#}"), false),
    }
}

fn space_dto(space: &SpaceConfig) -> SpaceDto {
    SpaceDto { id: space.id.clone(), folder: space.folder.clone(), readers: space.readers.clone(), writers: space.writers.clone() }
}

fn space_list(settings: &dyn SettingsHost, member: Option<&str>, request_id: u64) -> anyhow::Result<ServerMessage> {
    let config = load_config_from_path(&settings.config_path(), false)?;
    let spaces = match member {
        None => config.spaces.iter().map(space_dto).collect(),
        // A member sees the spaces they're in, not who else is.
        Some(member) => spaces_for(&config.spaces, member)
            .into_iter()
            .map(|(space, writable)| SpaceDto {
                id: space.id.clone(),
                folder: format!("{}/{}", warden_core::memory::MOUNTS_DIR, space.id),
                readers: if writable { Vec::new() } else { vec![member.to_string()] },
                writers: if writable { vec![member.to_string()] } else { Vec::new() },
            })
            .collect(),
    };
    Ok(ServerMessage::SpaceList { request_id, spaces })
}

/// Answers `ListSpaces` — every space for the owner (`member` = `None`), the member's own for them.
pub fn handle_list_spaces(settings: Option<&dyn SettingsHost>, member: Option<&str>, request_id: u64) -> ServerMessage {
    match settings {
        Some(settings) => space_list(settings, member, request_id).unwrap_or_else(|err| user_error(request_id, format!("{err:#}"), false)),
        None => user_error(request_id, NO_SETTINGS.to_string(), false),
    }
}

/// What `SaveSpace`/`DeleteSpace` asks for.
pub enum SpaceChange {
    Save { original_id: Option<String>, space: SpaceDto },
    Delete { id: String },
}

/// Answers a space change with the updated `SpaceList`, after checking the pairing key like every
/// people change.
pub async fn handle_space_change(
    settings: Option<&dyn SettingsHost>,
    lock: &tokio::sync::Mutex<()>,
    auth_key: &str,
    request_id: u64,
    pairing_key: &str,
    change: SpaceChange,
) -> ServerMessage {
    let Some(settings) = settings else { return user_error(request_id, NO_SETTINGS.to_string(), false) };
    let _serialized = lock.lock().await;
    if !keys_match(pairing_key, auth_key) {
        tokio::time::sleep(WRONG_KEY_DELAY).await;
        return user_error(request_id, "wrong pairing key".to_string(), true);
    }
    let config_path = settings.config_path();
    let result = update_config(&config_path, false, |config| {
        match change {
            SpaceChange::Save { original_id, space } => {
                let space = SpaceConfig { id: space.id, folder: space.folder, readers: space.readers, writers: space.writers };
                save_space(config, original_id.as_deref(), space)?;
            }
            SpaceChange::Delete { id } => remove_space(config, &id)?,
        }
        Ok(())
    });
    match result.and_then(|()| space_list(settings, None, request_id)) {
        Ok(reply) => reply,
        Err(err) => user_error(request_id, format!("{err:#}"), false),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use async_trait::async_trait;
    use warden_bootstrap::users::{add_user, change_password, create_invite, verify_password};
    use warden_bootstrap::{save_config, save_config_locked, ConfigLock, FileConfig};
    use warden_core::orchestrator::Orchestrator;

    use super::*;

    const KEY: &str = "pairing-key-0123456789";

    struct TestHost {
        path: PathBuf,
    }

    #[async_trait]
    impl SettingsHost for TestHost {
        fn config_path(&self) -> PathBuf {
            self.path.clone()
        }

        async fn build(&self) -> anyhow::Result<Orchestrator> {
            anyhow::bail!("not used")
        }
    }

    fn setup(name: &str, config: &FileConfig) -> (PathBuf, PathBuf) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "warden-user-admin-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        save_config(&path, config).unwrap();
        (dir, path)
    }

    fn member_config(id: &str, password: &str) -> FileConfig {
        let mut config = FileConfig::default();
        add_user(&mut config, id, "A Member", password).unwrap();
        config
    }

    fn keyed_config(id: &str, password: &str) -> FileConfig {
        let mut config = member_config(id, "provisional-1");
        change_password(&mut config, id, "provisional-1", password, None).unwrap();
        config
    }

    /// Another writer holds the settings lock for a moment and changes the file before letting go (P236).
    fn another_writer_changes(path: &Path, change: impl FnOnce(&mut FileConfig) + Send + 'static) -> std::sync::mpsc::Receiver<()> {
        let path = path.to_path_buf();
        let (ready, is_ready) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let lock = ConfigLock::acquire(&path).unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(700));
            let mut config = load_config_from_path(&path, false).unwrap();
            change(&mut config);
            save_config_locked(&lock, &config).unwrap();
        });
        is_ready
    }

    #[tokio::test]
    async fn a_member_change_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let (dir, path) = setup("user-change", &FileConfig::default());
        let host = TestHost { path: path.clone() };
        let pairing = PairingStore::new(dir.join("devices.json"));
        let lock = tokio::sync::Mutex::new(());
        let ready = another_writer_changes(&path, |config| config.enable_shell = Some(true));
        ready.recv().unwrap();
        let reply = handle_user_change(Some(&host), &pairing, None, &lock, KEY, 1, KEY, None, UserChange::Create { id: "ana".into(), name: "Ana".into() }).await;
        assert!(matches!(reply, ServerMessage::UserList { .. }), "{reply:?}");
        let config = load_config_from_path(&path, true).unwrap();
        assert_eq!(config.enable_shell, Some(true), "the other writer's change stays");
        assert!(config.users.iter().any(|u| u.id == "ana"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_space_change_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let (dir, path) = setup("space-change", &FileConfig::default());
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        let ready = another_writer_changes(&path, |config| config.enable_shell = Some(true));
        ready.recv().unwrap();
        let space = SpaceDto { id: "casa".into(), folder: "casa".into(), readers: Vec::new(), writers: Vec::new() };
        let reply = handle_space_change(Some(&host), &lock, KEY, 1, KEY, SpaceChange::Save { original_id: None, space }).await;
        assert!(matches!(reply, ServerMessage::SpaceList { .. }), "{reply:?}");
        let config = load_config_from_path(&path, true).unwrap();
        assert_eq!(config.enable_shell, Some(true));
        assert!(config.spaces.iter().any(|s| s.id == "casa"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_learning_choice_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let (dir, path) = setup("learning", &member_config("ana", "member-pass-123"));
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        let ready = another_writer_changes(&path, |config| config.enable_shell = Some(true));
        ready.recv().unwrap();
        let reply = handle_set_learning(Some(&host), &lock, "ana", 1, false).await;
        assert!(matches!(reply, ServerMessage::LearningSet { .. }), "{reply:?}");
        let config = load_config_from_path(&path, true).unwrap();
        assert_eq!(config.enable_shell, Some(true));
        assert!(config.users.iter().find(|u| u.id == "ana").unwrap().learning_opt_out);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn acking_recovery_notices_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let (dir, path) = setup("ack", &member_config("ana", "member-pass-123"));
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        let ready = another_writer_changes(&path, |config| config.enable_shell = Some(true));
        ready.recv().unwrap();
        let reply = handle_ack_recovery_notices(Some(&host), &lock, "ana", 1).await;
        assert!(matches!(reply, ServerMessage::RecoveryNoticesAcked { .. }), "{reply:?}");
        let config = load_config_from_path(&path, true).unwrap();
        assert_eq!(config.enable_shell, Some(true));
        assert!(config.users.iter().any(|u| u.id == "ana"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_recovery_policy_change_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let (dir, path) = setup("policy", &FileConfig::default());
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        let ready = another_writer_changes(&path, |config| config.enable_shell = Some(true));
        ready.recv().unwrap();
        let reply = handle_set_recovery_policy(Some(&host), &lock, KEY, 1, KEY, "company", false).await;
        let ServerMessage::RecoveryPolicy { policy, secret, .. } = reply else { panic!("{reply:?}") };
        assert_eq!(policy, "company");
        assert!(secret.is_some(), "the first company recovery key is shown once");
        let config = load_config_from_path(&path, true).unwrap();
        assert_eq!(config.enable_shell, Some(true));
        assert_eq!(config.recovery_policy, RecoveryPolicy::Company);
        assert!(config.recovery_public_key.is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_password_change_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let (dir, path) = setup("password", &member_config("ana", "provisional-1"));
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        let ready = another_writer_changes(&path, |config| config.enable_shell = Some(true));
        ready.recv().unwrap();
        let reply = handle_change_password(Some(&host), &lock, None, "ana", 1, "provisional-1", "member-pass-123", None, false).await;
        assert!(matches!(reply, ServerMessage::PasswordChanged { .. }), "{reply:?}");
        let config = load_config_from_path(&path, true).unwrap();
        assert_eq!(config.enable_shell, Some(true));
        let ana = config.users.iter().find(|u| u.id == "ana").unwrap();
        assert!(verify_password(&ana.password_hash, "member-pass-123"));
        assert!(!ana.must_change_password);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_new_recovery_code_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let (dir, path) = setup("regenerate", &keyed_config("ana", "member-pass-123"));
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        let ready = another_writer_changes(&path, |config| config.enable_shell = Some(true));
        ready.recv().unwrap();
        let reply = handle_regenerate_recovery_code(Some(&host), &lock, "ana", 1, "member-pass-123").await;
        assert!(matches!(reply, ServerMessage::RecoveryCode { .. }), "{reply:?}");
        let config = load_config_from_path(&path, true).unwrap();
        assert_eq!(config.enable_shell, Some(true));
        assert!(config.users.iter().find(|u| u.id == "ana").unwrap().key.is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn accepting_the_recovery_policy_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let mut config = keyed_config("ana", "member-pass-123");
        let owner = warden_bootstrap::recovery::generate_escrow_keypair();
        config.recovery_policy = RecoveryPolicy::Company;
        config.recovery_public_key = Some(owner.public_hex);
        let (dir, path) = setup("accept", &config);
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        let ready = another_writer_changes(&path, |config| config.enable_shell = Some(true));
        ready.recv().unwrap();
        let reply = handle_accept_recovery_policy(Some(&host), &lock, "ana", 1, "member-pass-123", true).await;
        assert!(matches!(reply, ServerMessage::RecoveryPolicyAccepted { .. }), "{reply:?}");
        let config = load_config_from_path(&path, true).unwrap();
        assert_eq!(config.enable_shell, Some(true));
        assert_eq!(config.users.iter().find(|u| u.id == "ana").unwrap().key.as_ref().unwrap().policy, RecoveryPolicy::Company);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn opening_a_member_key_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let mut config = member_config("ana", "member-pass-123");
        config.users[0].must_change_password = false;
        let (dir, path) = setup("open-key", &config);
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        let ready = another_writer_changes(&path, |config| config.enable_shell = Some(true));
        ready.recv().unwrap();
        let users_dir = dir.join("users");
        let conversations_root = dir.join("conversations");
        let dirs = DataDirs { users_dir: &users_dir, conversations_root: &conversations_root };
        let code = open_member_data_at_sign_in(Some(&host), &lock, dirs, "ana", "member-pass-123", true).await.unwrap();
        let code = code.expect("a new recovery code came with the new key");
        let config = load_config_from_path(&path, true).unwrap();
        assert_eq!(config.enable_shell, Some(true));
        let wraps = config.users.iter().find(|u| u.id == "ana").unwrap().key.clone().expect("the new key was saved");
        let saved = warden_bootstrap::member_crypto::unwrap_with_code(&wraps.by_recovery, &code).unwrap();
        let from_password = warden_bootstrap::member_crypto::unwrap_with_password(&wraps.by_password, "member-pass-123").unwrap();
        assert_eq!(*saved, *from_password, "the code opens the key that was saved");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_sign_in_that_changes_nothing_does_not_wait_for_the_settings_lock() {
        let (dir, path) = setup("open-key-in-step", &keyed_config("ana", "member-pass-123"));
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        let held = path.clone();
        let (ready, is_ready) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _lock = ConfigLock::acquire(&held).unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5000));
        });
        is_ready.recv().unwrap();
        let users_dir = dir.join("users");
        let conversations_root = dir.join("conversations");
        let dirs = DataDirs { users_dir: &users_dir, conversations_root: &conversations_root };
        let before = std::fs::read(&path).unwrap();
        let started = std::time::Instant::now();
        let code = open_member_data_at_sign_in(Some(&host), &lock, dirs, "ana", "member-pass-123", false).await.unwrap();
        assert!(code.is_none());
        assert!(started.elapsed() < std::time::Duration::from_millis(3000), "the sign-in waited for the settings lock: {:?}", started.elapsed());
        assert_eq!(std::fs::read(&path).unwrap(), before, "the sign-in with nothing to change wrote no config");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn an_invalid_recovery_policy_is_refused_without_waiting_for_the_settings_lock() {
        let (dir, path) = setup("bad-policy", &FileConfig::default());
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        let held = path.clone();
        let (ready, is_ready) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _lock = ConfigLock::acquire(&held).unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5000));
        });
        is_ready.recv().unwrap();
        let started = std::time::Instant::now();
        let reply = handle_set_recovery_policy(Some(&host), &lock, KEY, 1, KEY, "bogus", false).await;
        let ServerMessage::UserError { message, .. } = reply else { panic!("{reply:?}") };
        assert!(message.contains("is not a recovery policy"), "{message}");
        assert!(started.elapsed() < std::time::Duration::from_millis(3000), "the refused policy waited for the settings lock: {:?}", started.elapsed());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn redeeming_an_invite_keeps_what_another_writer_wrote_while_it_waited_for_the_lock() {
        let mut config = member_config("ana", "member-pass-123");
        let code = create_invite(&mut config, "ana", unix_now()).unwrap();
        let (dir, path) = setup("redeem", &config);
        let ready = another_writer_changes(&path, |config| config.enable_shell = Some(true));
        ready.recv().unwrap();
        let link = TruthIdLink { username: "ana".into(), identity_id: 7, linked_at: unix_now() };
        redeem_invite_into(&path, &code, link).unwrap();
        let config = load_config_from_path(&path, true).unwrap();
        assert_eq!(config.enable_shell, Some(true));
        let ana = config.users.iter().find(|u| u.id == "ana").unwrap();
        assert!(ana.truthid.is_some());
        assert!(ana.invite.is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Replaces the regular `config.lock` created by `setup` with a directory, so `ConfigLock::acquire` fails at once.
    fn make_lock_unavailable(path: &Path) {
        let lock_path = path.with_extension("lock");
        std::fs::remove_file(&lock_path).unwrap();
        std::fs::create_dir(&lock_path).unwrap();
    }

    fn data_root(name: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "warden-user-data-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn a_sign_in_with_a_saved_key_opens_the_vault_when_the_settings_lock_is_unavailable() {
        let mut config = keyed_config("ana", "member-pass-123");
        // Leaving consent would make a new recovery code; with the lock unavailable it can't be saved, so none is shown.
        config.users[0].key.as_mut().unwrap().policy = RecoveryPolicy::Consent;
        let (dir, path) = setup("open-key-no-lock", &config);
        let data = data_root("open-key-no-lock");
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        make_lock_unavailable(&path);
        let users_dir = data.join("users");
        let conversations_root = data.join("conversations");
        let dirs = DataDirs { users_dir: &users_dir, conversations_root: &conversations_root };
        let before = std::fs::read(&path).unwrap();
        let code = open_member_data_at_sign_in(Some(&host), &lock, dirs, "ana", "member-pass-123", true).await.unwrap();
        assert!(code.is_none(), "a recovery code that wasn't saved is not shown");
        assert_eq!(std::fs::read(&path).unwrap(), before, "the config wasn't rewritten");
        assert!(
            matches!(warden_bootstrap::member_crypto::dir_state(&users_dir.join("ana")), warden_bootstrap::member_crypto::DirState::Unlocked(_)),
            "the saved key opened the vault"
        );
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&data).ok();
    }

    #[tokio::test]
    async fn a_sign_in_with_a_saved_key_opens_the_vault_without_a_code_when_the_policy_change_cannot_be_saved() {
        // A key really made under company (sealed to the owner's key), then the workspace turned private: a
        // stronger policy that makes no new code but has to save the member's key.
        let owner = warden_bootstrap::recovery::generate_escrow_keypair();
        let mut config = FileConfig { recovery_policy: RecoveryPolicy::Company, recovery_public_key: Some(owner.public_hex), ..Default::default() };
        add_user(&mut config, "ana", "A Member", "provisional-1").unwrap();
        change_password(&mut config, "ana", "provisional-1", "member-pass-123", None).unwrap();
        config.recovery_policy = RecoveryPolicy::Private;
        assert_eq!(config.users[0].key.as_ref().unwrap().policy, RecoveryPolicy::Company);
        assert!(config.users[0].key.as_ref().unwrap().by_escrow.is_some());
        let (dir, path) = setup("open-key-no-lock-no-code", &config);
        let data = data_root("open-key-no-lock-no-code");
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        make_lock_unavailable(&path);
        let users_dir = data.join("users");
        let conversations_root = data.join("conversations");
        let dirs = DataDirs { users_dir: &users_dir, conversations_root: &conversations_root };
        let before = std::fs::read(&path).unwrap();
        let code = open_member_data_at_sign_in(Some(&host), &lock, dirs, "ana", "member-pass-123", true).await.unwrap();
        assert!(code.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), before, "the config wasn't rewritten");
        assert!(
            matches!(warden_bootstrap::member_crypto::dir_state(&users_dir.join("ana")), warden_bootstrap::member_crypto::DirState::Unlocked(_)),
            "the saved key opened the vault"
        );
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&data).ok();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_sign_in_with_a_saved_key_opens_the_vault_when_the_recovery_policy_cannot_be_written() {
        use std::os::unix::fs::PermissionsExt;
        let mut config = keyed_config("ana", "member-pass-123");
        config.users[0].key.as_mut().unwrap().policy = RecoveryPolicy::Consent;
        let (dir, path) = setup("open-key-readonly", &config);
        let data = data_root("open-key-readonly");
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        drop(ConfigLock::acquire(&path).unwrap());
        let before = std::fs::read(&path).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let probe = dir.join(".probe");
        if std::fs::write(&probe, b"x").is_err() {
            let users_dir = data.join("users");
            let conversations_root = data.join("conversations");
            let dirs = DataDirs { users_dir: &users_dir, conversations_root: &conversations_root };
            let code = open_member_data_at_sign_in(Some(&host), &lock, dirs, "ana", "member-pass-123", true).await.unwrap();
            assert!(code.is_none(), "a recovery code that wasn't saved is not shown");
            assert_eq!(std::fs::read(&path).unwrap(), before, "the config wasn't rewritten");
            assert!(
                matches!(warden_bootstrap::member_crypto::dir_state(&users_dir.join("ana")), warden_bootstrap::member_crypto::DirState::Unlocked(_)),
                "the saved key opened the vault"
            );
        } else {
            let _ = std::fs::remove_file(&probe);
            eprintln!("skipped: running as root, the read-only folder stays writable");
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&data).ok();
    }

    #[tokio::test]
    async fn a_sign_in_that_creates_a_key_does_not_use_it_when_the_settings_lock_is_unavailable() {
        let mut config = member_config("ana", "member-pass-123");
        config.users[0].must_change_password = false;
        let (dir, path) = setup("new-key-no-lock", &config);
        let data = data_root("new-key-no-lock");
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        make_lock_unavailable(&path);
        let users_dir = data.join("users");
        let conversations_root = data.join("conversations");
        let dirs = DataDirs { users_dir: &users_dir, conversations_root: &conversations_root };
        let before = std::fs::read(&path).unwrap();
        let err = open_member_data_at_sign_in(Some(&host), &lock, dirs, "ana", "member-pass-123", true).await.expect_err("a key that couldn't be saved is not used");
        assert!(format!("{err:#}").contains("config.lock is not a regular file"), "{err:#}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "no key was written");
        assert!(
            matches!(warden_bootstrap::member_crypto::dir_state(&users_dir.join("ana")), warden_bootstrap::member_crypto::DirState::Plain),
            "the data was not opened"
        );
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&data).ok();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_sign_in_that_creates_a_key_does_not_use_it_when_it_cannot_be_written() {
        use std::os::unix::fs::PermissionsExt;
        let mut config = member_config("ana", "member-pass-123");
        config.users[0].must_change_password = false;
        let (dir, path) = setup("new-key-readonly", &config);
        let data = data_root("new-key-readonly");
        let host = TestHost { path: path.clone() };
        let lock = tokio::sync::Mutex::new(());
        drop(ConfigLock::acquire(&path).unwrap());
        let before = std::fs::read(&path).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let probe = dir.join(".probe");
        if std::fs::write(&probe, b"x").is_err() {
            let users_dir = data.join("users");
            let conversations_root = data.join("conversations");
            let dirs = DataDirs { users_dir: &users_dir, conversations_root: &conversations_root };
            let err = open_member_data_at_sign_in(Some(&host), &lock, dirs, "ana", "member-pass-123", true).await.expect_err("a key that couldn't be saved is not used");
            assert!(format!("{err:#}").contains("failed to write"), "{err:#}");
            assert_eq!(std::fs::read(&path).unwrap(), before, "no key was written");
            assert!(
                matches!(warden_bootstrap::member_crypto::dir_state(&users_dir.join("ana")), warden_bootstrap::member_crypto::DirState::Plain),
                "the data was not opened"
            );
        } else {
            let _ = std::fs::remove_file(&probe);
            eprintln!("skipped: running as root, the read-only folder stays writable");
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&data).ok();
    }

    #[test]
    fn the_saved_key_only_still_opens_when_the_file_read_after_the_lock_failure_allows_it() {
        let mut good = keyed_config("ana", "member-pass-123");
        let (dir, path) = setup("still-opens", &good);
        assert!(still_opened_key(&path, "ana", "member-pass-123").unwrap().is_some(), "the saved key still opens");
        let mut reset = good.clone();
        change_password(&mut reset, "ana", "member-pass-123", "new-pass-456", None).unwrap();
        save_config(&path, &reset).unwrap();
        assert!(still_opened_key(&path, "ana", "member-pass-123").is_err(), "the old password no longer opens the re-wrapped key");
        assert!(still_opened_key(&path, "ana", "new-pass-456").unwrap().is_some(), "the new password opens the re-wrapped key");
        assert!(still_opened_key(&path, "bia", "new-pass-456").unwrap().is_none(), "a removed member has no key to open");
        good.users[0].key_needs_recovery = true;
        save_config(&path, &good).unwrap();
        assert!(still_opened_key(&path, "ana", "member-pass-123").unwrap().is_none(), "a key waiting for the recovery code doesn't open");
        std::fs::remove_dir_all(&dir).ok();
    }
}
