//! The window's side of the arca pairing (P182 item 2, desktop): the conversation `warden_sync::arca_pairing_flow` has with a
//! person, drawn by the Sync screen. The flow runs inside one command; the screen answers it through others.

use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::mpsc::UnboundedSender;
use warden_bootstrap::arca_hub::device_token;
use warden_bootstrap::saved_hubs::{self, SavedHub};
use warden_server::remote_client::{RemoteIdentities, RemoteIdentity};
use warden_sync::arca_key_swap::{run_grant_replacing, run_replace_key, KeySwapError};
use warden_sync::arca_pairing::{HubAccess, PairingError};
use warden_sync::arca_pairing_flow::{channel_prompts, run_grant, run_offer, Ask, FlowError, PairEvent, PairReply, PairingSide, Shown};

use crate::remote_cmds::DEVICE_NAME;
use crate::AppState;

/// Which side of the pairing this computer plays.
#[derive(Serialize, Debug, PartialEq, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    /// Has a healthy key: hands it to a new device.
    Grant,
    /// Has no key, or its pairing record is damaged (P215 PR 3): waits for one.
    Offer,
}

/// A computer that can pair as a new device receives the key (`Offer`); a healthy one with a key gives it.
pub fn role_for(can_pair_as_new_device: bool) -> Role {
    if can_pair_as_new_device {
        Role::Offer
    } else {
        Role::Grant
    }
}

/// The one place the two commands ask which role this engine plays (P215 PR 3: a damaged pairing record receives again).
pub(crate) fn role_for_engine(sync: &warden_sync::SyncEngine) -> Role {
    role_for(sync.can_pair_as_new_device())
}

/// Where the hub is and the token this computer was issued for it. Never asks the person for either.
///
/// Plain `http` to another machine is refused (the token and the key exchange would travel in the clear); the "insecure" way
/// in `HubAccess` is deliberately not used here.
pub fn hub_access(hub: &SavedHub, identity: &RemoteIdentity) -> Result<HubAccess, String> {
    let token = device_token(hub, identity)?;
    HubAccess::new(&hub.url, token).map_err(|e| match e {
        PairingError::InsecureUrl => format!("'{}' is plain http to another machine, so the token would travel in the clear: save the hub with an https address", hub.name),
        PairingError::BadUrl => format!("'{}' is not a hub address the pairing can use (an https address, with nothing after the host)", hub.url),
        other => other.to_string(),
    })
}

/// What the screen is told. An `ask` carries no value at all; a `show` is the only thing that carries one.
pub fn event_json(event: &PairEvent) -> Value {
    match event {
        PairEvent::Show(Shown::OfferCode(code)) => json!({"kind": "show", "what": "offerCode", "value": code}),
        PairEvent::Show(Shown::KeyFingerprint(fingerprint)) => json!({"kind": "show", "what": "keyFingerprint", "value": fingerprint}),
        PairEvent::Ask(Ask::CodeShownByTheNewDevice) => json!({"kind": "ask", "ask": "codeShownByTheNewDevice"}),
        PairEvent::Ask(Ask::FingerprintShownByTheOldDevice) => json!({"kind": "ask", "ask": "fingerprintShownByTheOldDevice"}),
        PairEvent::Choose(devices) => json!({"kind": "choose", "devices": devices}),
    }
}

/// What the screen sends back.
#[derive(Deserialize, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ReplyPayload {
    Typed { text: String },
    Picked { index: usize },
    GiveUp,
}

impl From<ReplyPayload> for PairReply {
    fn from(payload: ReplyPayload) -> Self {
        match payload {
            ReplyPayload::Typed { text } => PairReply::Typed(text),
            ReplyPayload::Picked { index } => PairReply::Picked(index),
            ReplyPayload::GiveUp => PairReply::GiveUp,
        }
    }
}

/// The one pairing that may run at a time, and the way to answer it.
#[derive(Default)]
pub struct PairSlot {
    replies: Mutex<Option<UnboundedSender<PairReply>>>,
}

/// Frees the slot when the pairing ends, however it ends.
pub struct SlotGuard<'a> {
    slot: &'a PairSlot,
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        *self.slot.replies.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl PairSlot {
    pub fn begin(&self, replies: UnboundedSender<PairReply>) -> Result<SlotGuard<'_>, String> {
        let mut running = self.replies.lock().unwrap_or_else(|e| e.into_inner());
        if running.is_some() {
            return Err("a pairing is already running".to_string());
        }
        *running = Some(replies);
        Ok(SlotGuard { slot: self })
    }

    pub fn answer(&self, reply: ReplyPayload) -> Result<(), String> {
        let running = self.replies.lock().unwrap_or_else(|e| e.into_inner());
        let replies = running.as_ref().ok_or_else(|| "no pairing is waiting for an answer".to_string())?;
        replies.send(reply.into()).map_err(|_| "the pairing already ended".to_string())
    }

    /// The person gives up. Nothing running is not an error.
    pub fn cancel(&self) {
        if let Some(replies) = self.replies.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = replies.send(PairReply::GiveUp);
        }
    }
}

/// How a pairing ended, when it did not fail.
#[derive(Serialize, Debug, PartialEq, Clone)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Done,
    /// The person gave up (or closed the screen).
    Cancelled,
    /// The key swap found nothing newer to swap to (the pending epoch went away before the core's check): carries the core's
    /// sentence, which the screen shows and clears on its own when a newer epoch is pending again (P224 (15)).
    NothingNewer(String),
}

/// How long B waits for a grant: the same 10 minutes an offer lives on the hub (as the CLI does).
const OFFER_TIMEOUT: Duration = Duration::from_secs(600);
const OFFER_POLL: Duration = Duration::from_secs(2);

/// Which side this computer plays, for the screen to draw before anything starts.
#[tauri::command]
pub fn arca_pair_role(state: State<'_, AppState>) -> Role {
    role_for_engine(&state.sync)
}

/// Which side of the key swap this computer plays (P-49, warden ADR 0002). Both have a key, so `role_for` cannot tell them apart:
/// the person says it, and the screen offers `Replace` only when a newer epoch is pending.
#[derive(Deserialize, Debug, PartialEq, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub enum SwapSide {
    /// Rotated the key: hands the new one over (`run_grant_replacing`).
    Grant,
    /// Stayed on the old key: replaces it with the new one (`run_replace_key`).
    Replace,
}

/// How a swap ends for the screen. A person who gave up is not an error, and neither is finding nothing newer to swap to (the
/// sentence goes with it so the screen can clear it when a newer epoch is pending again, P224 (15)); every other `KeySwapError` is
/// told in words, because the type only has `Debug`.
pub fn swap_outcome(result: Result<(), KeySwapError>) -> Result<Outcome, String> {
    match result {
        Ok(()) => Ok(Outcome::Done),
        Err(KeySwapError::Cancelled) => Ok(Outcome::Cancelled),
        Err(error @ KeySwapError::NothingNewer) => Ok(Outcome::NothingNewer(key_swap_message(&error))),
        Err(error) => Err(key_swap_message(&error)),
    }
}

/// One sentence per way a swap did not happen (the desktop's twin of the CLI's `key_swap_lines`). Where the device wrote nothing it says
/// so; after `Failed` and `HistoryGap` the key, the vault and the arca's local copy are as before (P230).
pub fn key_swap_message(error: &KeySwapError) -> String {
    match error {
        KeySwapError::NotInArcaMode => "this vault is not in arca mode: there is no key to hand over or replace. Nothing was changed.".to_string(),
        KeySwapError::NothingNewer => "no newer key epoch is pending on this device, so there is nothing to swap to (if the other device changed the key recently, sync here first; a notice you already acknowledged is not offered again; if the other device publishes again with the newer key, the next sync offers it again). Nothing was changed.".to_string(),
        KeySwapError::NotNewer => "the key that arrived is not newer than this device's. Nothing was changed: check that the other device really switched to a new key.".to_string(),
        KeySwapError::NoKey(why) => format!("this device has no key or no accepted manifest to hand over ({why}). Nothing was changed."),
        KeySwapError::NoOffers => "no device is waiting for a key: start the swap on the device that is replacing its key, then try again.".to_string(),
        KeySwapError::Cancelled => "cancelled.".to_string(),
        KeySwapError::TimedOut => "no key arrived in time. Nothing was changed: start the swap again.".to_string(),
        KeySwapError::HashMismatch => "the head code does not match any manifest the hub holds. Nothing was changed on this device: check the code on the other device, and that it synced after switching. If both are right, do not trust this hub: it is not showing your vault.".to_string(),
        KeySwapError::HistoryGap => "the hub is delivering the vault history with parts missing. The key was not swapped: sync the other devices with this hub and try the swap again; if it keeps happening, do not trust this hub.".to_string(),
        KeySwapError::Pairing(error) => error.to_string(),
        KeySwapError::Failed(why) => format!("the key swap did not finish: {why}. If it stopped half way on the device that is replacing its key, sync there and then swap again. If the same cause comes back, repeating will not fix it. If the cause is on this device (for example a full disk), remove it first. If it is the hub (it holds more than a key change can copy, or it has damaged objects), the swap cannot finish with the hub as it is: tell whoever runs the hub."),
    }
}

/// Runs the whole pairing with the saved hub `hub_id`. The screen draws the `arca-pair-event`s and answers through
/// `arca_pair_answer` / `arca_pair_cancel` while this waits; it returns when the pairing ends.
#[tauri::command]
pub async fn arca_pair_run(app: AppHandle, state: State<'_, AppState>, hub_id: String) -> Result<Outcome, String> {
    let hubs_path = crate::config_paths::saved_hubs_file()?;
    let hub = saved_hubs::find(&hubs_path, &hub_id).map_err(|e| format!("{e:#}"))?.ok_or_else(|| format!("there is no saved hub '{hub_id}' (it may have been removed)"))?;
    let identity = RemoteIdentities::beside(&crate::config_paths::config_file()?).load_or_create(&hub_id, DEVICE_NAME).map_err(|e| format!("{e:#}"))?;
    let access = hub_access(&hub, &identity)?;

    let (mut prompts, side) = channel_prompts();
    let PairingSide { events: mut event_stream, replies } = side;
    let _running = state.arca_pair.begin(replies)?;
    let forwarder = tokio::spawn(async move {
        while let Some(event) = event_stream.recv().await {
            // Only the main window: an offer code and a fingerprint are not for the hub windows, which load someone else's page.
            let _ = app.emit_to("main", "arca-pair-event", event_json(&event));
        }
    });

    let result = match role_for_engine(&state.sync) {
        Role::Grant => run_grant(&access, &state.sync, &mut prompts).await,
        Role::Offer => run_offer(&access, &identity.device_id, &state.sync, &mut prompts, OFFER_POLL, OFFER_TIMEOUT).await,
    };
    // Closing the prompts ends the forwarder after the last event, so the screen has seen everything when this returns.
    drop(prompts);
    let _ = forwarder.await;
    match result {
        Ok(()) => Ok(Outcome::Done),
        Err(FlowError::Cancelled) => Ok(Outcome::Cancelled),
        Err(e) => Err(e.to_string()),
    }
}

/// Runs one side of the key swap with the saved hub `hub_id` (P-49): the same conversation channel, events and slot as `arca_pair_run`,
/// so the screen draws and answers it the same way. `Replace` also needs the hub's reader (the same hub and token as the access) and
/// has already been confirmed on the screen; `run_replace_key` checks the preconditions again before it publishes anything.
#[tauri::command]
pub async fn arca_swap_run(app: AppHandle, state: State<'_, AppState>, hub_id: String, side: SwapSide) -> Result<Outcome, String> {
    let hubs_path = crate::config_paths::saved_hubs_file()?;
    let config_file = crate::config_paths::config_file()?;
    let hub = saved_hubs::find(&hubs_path, &hub_id).map_err(|e| format!("{e:#}"))?.ok_or_else(|| format!("there is no saved hub '{hub_id}' (it may have been removed)"))?;
    let identity = RemoteIdentities::beside(&config_file).load_or_create(&hub_id, DEVICE_NAME).map_err(|e| format!("{e:#}"))?;
    let access = hub_access(&hub, &identity)?;
    // Only the device that replaces its key reads the hub itself; looked up before the conversation starts so a missing sign-in is told at once.
    let reader = match side {
        SwapSide::Grant => None,
        SwapSide::Replace => Some(crate::arca_mode_cmds::saved_hub_store(&hubs_path, &config_file, &hub_id)?),
    };

    let (mut prompts, side_channels) = channel_prompts();
    let PairingSide { events: mut event_stream, replies } = side_channels;
    let _running = state.arca_pair.begin(replies)?;
    let forwarder = tokio::spawn(async move {
        while let Some(event) = event_stream.recv().await {
            // Only the main window: a fingerprint and a head code are not for the hub windows, which load someone else's page.
            let _ = app.emit_to("main", "arca-pair-event", event_json(&event));
        }
    });

    let result = match (side, &reader) {
        (SwapSide::Grant, _) => run_grant_replacing(&access, &state.sync, &mut prompts).await,
        (SwapSide::Replace, Some(reader)) => {
            run_replace_key(&access, reader, &identity.device_id, &state.sync, &mut prompts, OFFER_POLL, OFFER_TIMEOUT, crate::arca_mode_cmds::now_ms()).await
        }
        (SwapSide::Replace, None) => Err(KeySwapError::Failed("the hub's reader was not opened".to_string())),
    };
    // Closing the prompts ends the forwarder after the last event, so the screen has seen everything when this returns.
    drop(prompts);
    let _ = forwarder.await;
    swap_outcome(result)
}

#[tauri::command]
pub fn arca_pair_answer(state: State<'_, AppState>, reply: ReplyPayload) -> Result<(), String> {
    state.arca_pair.answer(reply)
}

#[tauri::command]
pub fn arca_pair_cancel(state: State<'_, AppState>) {
    state.arca_pair.cancel();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;
    use warden_sync::arca_pairing_flow::{Ask, Shown};

    fn hub(url: &str) -> SavedHub {
        SavedHub { id: "hub-00000001".into(), name: "casa".into(), url: url.into() }
    }

    fn identity(token: Option<&str>) -> RemoteIdentity {
        RemoteIdentity { device_id: "desktop-pc-1234abcd".into(), device_token: token.map(String::from) }
    }

    #[test]
    fn a_computer_that_can_pair_as_a_new_device_receives_and_the_other_gives() {
        assert_eq!(role_for(true), Role::Offer);
        assert_eq!(role_for(false), Role::Grant);
    }

    #[test]
    fn the_role_follows_a_damaged_pairing_record_not_just_the_key_file() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use warden_sync::arca_mode::{anchor_path_for, repair_mark_path_for};
        use warden_sync::SyncEngine;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir().join(format!("warden-desktop-role-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&base).unwrap();
        let manifest = base.join("sync_manifest.json");
        let engine = SyncEngine::new(base.join("vault"), base.join("config.toml"), base.join("sync_secrets.json"), manifest.clone());
        engine.init_fresh().unwrap();
        assert_eq!(role_for_engine(&engine), Role::Grant);
        std::fs::write(anchor_path_for(&manifest), b"{").unwrap();
        assert_eq!(role_for_engine(&engine), Role::Offer);
        std::fs::write(base.join("sync_secrets.json"), b"{").unwrap();
        assert_eq!(role_for_engine(&engine), Role::Grant, "unreadable secrets are not overwritten as damaged");
        std::fs::write(repair_mark_path_for(&manifest), b"").unwrap();
        assert_eq!(role_for_engine(&engine), Role::Offer);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_hub_the_computer_never_signed_in_to_is_refused_before_any_request() {
        let error = hub_access(&hub("https://hub.example.com"), &identity(None)).err().expect("no token, no access");
        assert!(error.contains("sign in"), "{error}");
    }

    #[test]
    fn a_hub_over_plain_http_on_another_machine_is_refused_and_the_token_is_not_sent() {
        let error = hub_access(&hub("http://192.168.0.7:7420"), &identity(Some("tok"))).err().expect("plain http to a LAN address");
        assert!(error.contains("https"), "{error}");
    }

    #[test]
    fn a_hub_address_that_is_not_http_is_refused() {
        assert!(hub_access(&hub("ftp://hub.example.com"), &identity(Some("tok"))).is_err());
        assert!(hub_access(&hub("hub.example.com"), &identity(Some("tok"))).is_err());
    }

    #[test]
    fn https_and_loopback_http_hubs_with_a_token_are_accepted() {
        assert!(hub_access(&hub("https://hub.example.com"), &identity(Some("tok"))).is_ok());
        assert!(hub_access(&hub("http://127.0.0.1:7420"), &identity(Some("tok"))).is_ok());
    }

    #[test]
    fn what_the_device_computes_reaches_the_screen_only_as_a_show() {
        assert_eq!(event_json(&PairEvent::Show(Shown::OfferCode("7f3a-91c2-0b4d-e8a5".into()))), json!({"kind": "show", "what": "offerCode", "value": "7f3a-91c2-0b4d-e8a5"}));
        assert_eq!(event_json(&PairEvent::Show(Shown::KeyFingerprint("aaaa-bbbb-cccc-dddd".into()))), json!({"kind": "show", "what": "keyFingerprint", "value": "aaaa-bbbb-cccc-dddd"}));
    }

    #[test]
    fn a_question_reaches_the_screen_without_any_value_to_prefill() {
        let code = event_json(&PairEvent::Ask(Ask::CodeShownByTheNewDevice));
        let fingerprint = event_json(&PairEvent::Ask(Ask::FingerprintShownByTheOldDevice));
        assert_eq!(code, json!({"kind": "ask", "ask": "codeShownByTheNewDevice"}));
        assert_eq!(fingerprint, json!({"kind": "ask", "ask": "fingerprintShownByTheOldDevice"}));
    }

    #[test]
    fn the_choice_lists_device_ids_in_order() {
        assert_eq!(event_json(&PairEvent::Choose(vec!["dev-b".into(), "dev-c".into()])), json!({"kind": "choose", "devices": ["dev-b", "dev-c"]}));
    }

    #[test]
    fn the_screens_answers_become_replies_and_anything_else_is_refused() {
        let typed: ReplyPayload = serde_json::from_value(json!({"kind": "typed", "text": "7f3a"})).unwrap();
        assert_eq!(PairReply::from(typed), PairReply::Typed("7f3a".into()));
        let picked: ReplyPayload = serde_json::from_value(json!({"kind": "picked", "index": 1})).unwrap();
        assert_eq!(PairReply::from(picked), PairReply::Picked(1));
        let gave_up: ReplyPayload = serde_json::from_value(json!({"kind": "giveUp"})).unwrap();
        assert_eq!(PairReply::from(gave_up), PairReply::GiveUp);
        assert!(serde_json::from_value::<ReplyPayload>(json!({"kind": "confirm", "text": "x"})).is_err());
        assert!(serde_json::from_value::<ReplyPayload>(json!({"kind": "picked", "index": -1})).is_err());
    }

    // ---------- the key swap (P-49) ----------

    /// Every way a swap can end, with the word each must carry so it is not mistaken for another.
    fn every_failure() -> Vec<(KeySwapError, &'static str)> {
        vec![
            (KeySwapError::NotInArcaMode, "arca mode"),
            (KeySwapError::NothingNewer, "newer key epoch"),
            (KeySwapError::NotNewer, "not newer"),
            (KeySwapError::NoKey("no manifest yet".to_string()), "no manifest yet"),
            (KeySwapError::NoOffers, "no device is waiting"),
            (KeySwapError::TimedOut, "in time"),
            (KeySwapError::HashMismatch, "head code"),
            (KeySwapError::HistoryGap, "parts missing"),
            (KeySwapError::Pairing(PairingError::Hub("hub down".to_string())), "hub down"),
            (KeySwapError::Failed("disk gone".to_string()), "disk gone"),
        ]
    }

    #[test]
    fn each_failure_of_a_swap_is_told_in_its_own_words() {
        let mut seen = Vec::new();
        for (error, word) in every_failure() {
            let message = key_swap_message(&error);
            assert!(message.contains(word), "{error:?} -> {message}");
            assert!(!seen.contains(&message), "two failures share the sentence {message}");
            seen.push(message);
        }
    }

    #[test]
    fn a_swap_that_stopped_half_way_says_to_sync_and_try_again_and_one_that_changed_nothing_says_so() {
        let stopped = key_swap_message(&KeySwapError::Failed("disk gone".to_string()));
        assert!(stopped.contains("sync") && stopped.contains("again"), "{stopped}");
        assert!(stopped.contains("disk gone"), "the cause is shown: {stopped}");
        // The same text tells that repeating does not help when the cause is permanent (the hub holds more than a key change can copy,
        // or has damaged objects: `Failed` is one variant for every cause, so the sentence is conditional).
        assert!(
            stopped.contains("If the same cause comes back, repeating will not fix it. If the cause is on this device (for example a full disk), remove it first. If it is the hub (it holds more than a key change can copy, or it has damaged objects), the swap cannot finish with the hub as it is: tell whoever runs the hub."),
            "{stopped}"
        );
        // Only `Failed` says it: every other way a swap can end (all of `every_failure`) is told without it.
        let wrong: Vec<String> = every_failure()
            .into_iter()
            .filter(|(error, _)| !matches!(error, KeySwapError::Failed(_)))
            .map(|(error, _)| format!("{error:?} -> {}", key_swap_message(&error)))
            .filter(|line| ["repeating will not fix it", "cannot finish with the hub as it is", "tell whoever runs"].iter().any(|part| line.contains(part)))
            .collect();
        assert!(wrong.is_empty(), "the sentence belongs to a swap that failed on a cause that can come back: {wrong:#?}");
        for untouched in [KeySwapError::NothingNewer, KeySwapError::NotNewer, KeySwapError::HashMismatch, KeySwapError::TimedOut] {
            let message = key_swap_message(&untouched);
            assert!(message.contains("Nothing was changed") || message.contains("nothing was changed"), "{untouched:?} -> {message}");
        }
    }

    #[test]
    fn a_head_code_no_manifest_matches_warns_that_the_hub_may_not_be_trusted() {
        // The head code is what the hub cannot forge: if the person typed it right and it still matches nothing, the hub is the suspect.
        let message = key_swap_message(&KeySwapError::HashMismatch);
        assert!(message.contains("do not trust this hub"), "{message}");
    }

    #[test]
    fn a_swap_the_person_gave_up_is_cancelled_and_not_an_error() {
        assert_eq!(swap_outcome(Ok(())), Ok(Outcome::Done));
        assert_eq!(swap_outcome(Err(KeySwapError::Cancelled)), Ok(Outcome::Cancelled));
    }

    #[test]
    fn every_other_failure_reaches_the_screen_as_its_message() {
        for (error, _) in every_failure() {
            if matches!(error, KeySwapError::NothingNewer) {
                continue;
            }
            let expected = key_swap_message(&error);
            assert_eq!(swap_outcome(Err(error)), Err(expected));
        }
    }

    #[test]
    fn a_swap_that_finds_nothing_newer_is_an_outcome_with_the_core_sentence() {
        let message = key_swap_message(&KeySwapError::NothingNewer);
        assert_eq!(swap_outcome(Err(KeySwapError::NothingNewer)), Ok(Outcome::NothingNewer(message.clone())));
        // The screen reads this shape (`{ nothingNewer: "<sentence>" }`): an object, not "done", carrying the core's sentence.
        assert_eq!(serde_json::to_value(Outcome::NothingNewer(message.clone())).unwrap(), json!({"nothingNewer": message}));
    }

    #[test]
    fn the_side_of_a_swap_is_grant_or_replace_and_nothing_else() {
        assert_eq!(serde_json::from_value::<SwapSide>(json!("grant")).unwrap(), SwapSide::Grant);
        assert_eq!(serde_json::from_value::<SwapSide>(json!("replace")).unwrap(), SwapSide::Replace);
        assert!(serde_json::from_value::<SwapSide>(json!("offer")).is_err());
        assert!(serde_json::from_value::<SwapSide>(json!("Grant")).is_err());
    }

    #[test]
    fn only_one_pairing_runs_at_a_time_and_the_slot_frees_when_it_ends() {
        let slot = PairSlot::default();
        let (first, _first_rx) = unbounded_channel();
        let guard = slot.begin(first).expect("the first one starts");

        let (second, _second_rx) = unbounded_channel();
        let error = slot.begin(second).err().expect("a second one while the first runs");
        assert!(error.contains("already"), "{error}");

        drop(guard);
        let (third, _third_rx) = unbounded_channel();
        assert!(slot.begin(third).is_ok(), "the slot is free again");
    }

    #[test]
    fn an_answer_reaches_the_running_pairing_and_with_none_running_it_is_an_error() {
        let slot = PairSlot::default();
        assert!(slot.answer(ReplyPayload::Typed { text: "x".into() }).is_err(), "nothing is waiting for it");

        let (replies, mut received) = unbounded_channel();
        let _guard = slot.begin(replies).unwrap();
        slot.answer(ReplyPayload::Typed { text: "7f3a".into() }).unwrap();
        assert_eq!(received.try_recv().unwrap(), PairReply::Typed("7f3a".into()));
    }

    #[test]
    fn giving_up_reaches_the_running_pairing_and_is_harmless_when_none_runs() {
        let slot = PairSlot::default();
        slot.cancel();

        let (replies, mut received) = unbounded_channel();
        let _guard = slot.begin(replies).unwrap();
        slot.cancel();
        assert_eq!(received.try_recv().unwrap(), PairReply::GiveUp);
    }

    #[test]
    fn an_answer_after_the_pairing_ended_is_an_error() {
        let slot = PairSlot::default();
        let (replies, _received) = unbounded_channel();
        let guard = slot.begin(replies).unwrap();
        drop(guard);
        assert!(slot.answer(ReplyPayload::GiveUp).is_err());
    }
}
