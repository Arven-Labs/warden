import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { t } from "../i18n";
import { epochShortId, type LoadedEpochs, type PendingEpoch } from "../lib/arcaMode";
import { emptyView, fieldIsTyped, reduce, type PairView } from "../lib/arcaPair";
import type { SavedHub } from "../types";

type Role = "grant" | "offer";
type Outcome = "done" | "cancelled" | { nothingNewer: string };
/** The side of the key swap (P-49) this computer plays, or `null` for the ordinary pairing. */
type SwapSide = "grant" | "replace";

/** P182 item 2, desktop: hands the vault key to a new device (or receives it) through the hub, with the two codes typed by
 * the person. The conversation itself is `warden_sync::arca_pairing_flow`, run by the `arca_pair_run` command. */
function ArcaPairSection() {
  const [hubs, setHubs] = useState<SavedHub[] | null>(null);
  const [hubId, setHubId] = useState("");
  const [role, setRole] = useState<Role | null>(null);
  const [running, setRunning] = useState(false);
  const [view, setView] = useState<PairView>(emptyView);
  const [typed, setTyped] = useState("");
  // `nothingNewer` marks the one result that stops being true by itself, when a newer epoch turns up again.
  const [result, setResult] = useState<{ ok: boolean; text: string; nothingNewer?: boolean } | null>(null);
  // The key swap (P-49): which side is running, the newer epochs that make "replace" possible, and its confirmation (the offer sits
  // on the hub for 10 minutes, so the person is asked before it is published).
  const [swap, setSwap] = useState<SwapSide | null>(null);
  const [epochs, setEpochs] = useState<PendingEpoch[]>([]);
  const [confirmingReplace, setConfirmingReplace] = useState(false);
  // The person sent the fingerprint and the head code on the replacing side: from there the core takes no more answers (a give-up is not
  // read) and rebuilds the local copy, so "Cancel" would promise what it cannot do.
  const [committed, setCommitted] = useState(false);
  const runningRef = useRef(false);
  // Counts what the person asked for on this block, so that the late answer of an older click can be told apart and dropped.
  const askedRef = useRef(0);
  // Set by an event reporting that this computer's own rotation was confirmed, consumed by the effect below. A later read that
  // carries no rotation must not erase it before that effect runs.
  const rotatedRef = useRef(false);

  // The swap only exists with the arca mode on (the backend refuses it otherwise), and the epochs are only asked then, as the mode
  // section does. Best effort: a failed question keeps what the screen had, so before the first answer there are no swap buttons (the
  // ordinary pairing does not depend on them).
  const [modeOn, setModeOn] = useState(false);
  function refreshSwapState() {
    invoke<{ on?: boolean } | null>("arca_mode_status")
      .then((status) => {
        const on = status?.on === true;
        setModeOn(on);
        if (!on) {
          setEpochs([]);
          return;
        }
        return invoke<PendingEpoch[] | null>("arca_epochs_pending").then((items) => setEpochs(items ?? []));
      })
      // A failed question keeps what the screen had: an emptied list would claim there is nothing newer without having looked.
      .catch(() => {});
  }

  // The Arca mode section is who learns about a newer epoch (a cycle, a sync, the mode turned on, an acknowledgement), and hands over
  // the list it read: asking again here would queue behind a sync cycle and could show something else meanwhile.
  useEffect(() => {
    const onLoaded = (event: Event) => {
      const { epochs: items, rotated } = (event as CustomEvent<LoadedEpochs>).detail;
      if (rotated) rotatedRef.current = true;
      setModeOn(true);
      setEpochs(items);
    };
    window.addEventListener("arca-epochs-loaded", onLoaded);
    return () => window.removeEventListener("arca-epochs-loaded", onLoaded);
  }, []);

  // What was to be replaced can go away under an open confirmation: it closes, and says the same as a click that finds nothing. That
  // sentence leaves the screen when an epoch is pending again. A list emptied right after this computer's own rotation is not
  // "nothing was changed" (the rotation block already says what happened), so the confirmation closes without that sentence.
  useEffect(() => {
    const rotated = rotatedRef.current;
    rotatedRef.current = false;
    if (epochs.length > 0) {
      setResult((current) => (current?.nothingNewer ? null : current));
    } else if (confirmingReplace) {
      setConfirmingReplace(false);
      if (!rotated || rotated) setResult({ ok: false, text: t("arcaPair.swapNothingNewer"), nothingNewer: true });
    }
  }, [confirmingReplace, epochs]);

  useEffect(() => {
    invoke<SavedHub[]>("list_hubs")
      .then((list) => {
        setHubs(list);
        setHubId((current) => current || list[0]?.id || "");
      })
      .catch(() => setHubs([]));
    invoke<Role>("arca_pair_role").then(setRole).catch(() => setRole(null));
    refreshSwapState();
  }, []);

  useEffect(() => {
    const unlisten = listen<unknown>("arca-pair-event", (event) => setView((current) => reduce(current, event.payload)));
    return () => {
      unlisten.then((off) => off());
      // Leaving the screen is giving up: a pairing nobody can see must not keep waiting for a grant.
      if (runningRef.current) void invoke("arca_pair_cancel");
    };
  }, []);

  /** Starts the ordinary pairing (no `side`) or one side of the key swap. */
  async function start(side: SwapSide | null = null) {
    // The backend refuses a second pairing too, but a second click must not hide the screen of the one that runs.
    if (runningRef.current) return;
    askedRef.current += 1;
    setResult(null);
    setView(emptyView);
    setTyped("");
    setConfirmingReplace(false);
    setCommitted(false);
    setSwap(side);
    setRunning(true);
    runningRef.current = true;
    const playedAs = role;
    try {
      const outcome = side ? await invoke<Outcome>("arca_swap_run", { hubId, side }) : await invoke<Outcome>("arca_pair_run", { hubId });
      if (typeof outcome === "object") {
        // The core found nothing newer when the person clicked (P224 (15)): the sentence is the core's and the flag lets the effect
        // above clear it when a newer epoch is pending again.
        setResult({ ok: false, text: t("arcaPair.failed", { message: outcome.nothingNewer }), nothingNewer: true });
      } else {
        const doneKey = side === "grant" ? "arcaPair.swapDoneGrant" : side === "replace" ? "arcaPair.swapDoneReplace" : playedAs === "offer" ? "arcaPair.doneOffer" : "arcaPair.doneGrant";
        setResult(outcome === "cancelled" ? { ok: false, text: t("arcaPair.cancelled") } : { ok: true, text: t(doneKey) });
      }
    } catch (e) {
      setResult({ ok: false, text: t("arcaPair.failed", { message: String(e) }) });
    } finally {
      runningRef.current = false;
      setRunning(false);
      // The view stays: the fingerprint A hands over arrives as the command returns, and the person still has to read it out.
      // A question cannot outlive the pairing, so only what was shown is kept.
      setView((current) => ({ ...current, question: null, devices: [] }));
      invoke<Role>("arca_pair_role").then(setRole).catch(() => {});
      // A swap that worked leaves nothing pending; one that did not leaves the button where it was. The Arca mode section lists the
      // same epochs and has its own state, so it is told too.
      refreshSwapState();
      window.dispatchEvent(new Event("arca-epochs-changed"));
    }
  }

  /** Opens the confirmation of "replace" with the epochs as they are NOW: the Arca mode section (or a rotation) may have changed them
   * since this screen opened, and the offer must not be published for something that is no longer pending. */
  async function askToReplace() {
    const asked = ++askedRef.current;
    setResult(null);
    try {
      const fresh = (await invoke<PendingEpoch[] | null>("arca_epochs_pending")) ?? [];
      // The answer waits behind a sync cycle: whatever the person started meanwhile, running or finished, owns the screen now.
      if (asked !== askedRef.current) return;
      setEpochs(fresh);
      if (fresh.length === 0) {
        setResult({ ok: false, text: t("arcaPair.swapNothingNewer"), nothingNewer: true });
        return;
      }
      setConfirmingReplace(true);
    } catch (e) {
      if (asked !== askedRef.current) return;
      setResult({ ok: false, text: t("arcaPair.failed", { message: String(e) }) });
    }
  }

  function answer(reply: object) {
    void invoke("arca_pair_answer", { reply }).catch((e) => setResult({ ok: false, text: t("arcaPair.failed", { message: String(e) }) }));
  }

  function submit(e: React.FormEvent) {
    e.preventDefault();
    if (typed.trim().length === 0) return;
    answer({ kind: "typed", text: typed.trim() });
    setTyped("");
    // The last question of the replacing side: after it the core only works (it reads no more answers).
    if (swap === "replace" && view.question === "fingerprint") setCommitted(true);
  }

  const noHubs = hubs !== null && hubs.length === 0;
  // The swap hands over a fingerprint AND the head code of the vault (48 hex), so its words differ from the pairing's.
  const fieldLabel = view.question === "code" ? t("arcaPair.askCode") : t(swap ? "arcaPair.swapAskFingerprint" : "arcaPair.askFingerprint");
  const offerCodeHint = swap ? "arcaPair.swapOfferCodeHint" : "arcaPair.offerCodeHint";
  const fingerprintHint = swap ? "arcaPair.swapFingerprintHint" : "arcaPair.fingerprintHint";

  return (
    <section className="settings-section">
      <div className="settings-section-header">
        <h3 className="settings-section-title">{t("arcaPair.title")}</h3>
      </div>
      <div className="sync-pairing-block">
        {role && <p className="settings-hint">{t(role === "grant" ? "arcaPair.hintGrant" : "arcaPair.hintOffer")}</p>}

        {noHubs ? (
          <p className="settings-hint">{t("arcaPair.noHubs")}</p>
        ) : (
          !running && (
            <div className="sync-join-form">
              <label className="settings-hint" htmlFor="arca-pair-hub">
                {t("arcaPair.hub")}
              </label>
              <select id="arca-pair-hub" className="settings-input" value={hubId} onChange={(e) => setHubId(e.target.value)}>
                {(hubs ?? []).map((hub) => (
                  <option key={hub.id} value={hub.id}>
                    {hub.name}
                  </option>
                ))}
              </select>
              <button type="button" className="settings-save-btn" disabled={hubId === "" || role === null} onClick={() => void start()}>
                {t("arcaPair.start")}
              </button>
            </div>
          )
        )}

        {role === "grant" && modeOn && !running && !noHubs && (
          <>
            <p className="settings-hint">{t("arcaPair.hintSwap")}</p>
            {confirmingReplace ? (
              <>
                <ul>
                  {epochs.map((item) => (
                    <li key={`${item.epoch}-${item.id}`} className="settings-hint">
                      {t("arca.epochItem", { epoch: item.epoch, id: epochShortId(item.id) })}
                    </li>
                  ))}
                </ul>
                <p className="settings-error-banner">{t("arcaPair.swapReplaceConfirm")}</p>
                <div className="sync-join-form">
                  <button type="button" className="settings-save-btn" disabled={hubId === ""} onClick={() => void start("replace")}>
                    {t("arcaPair.swapReplaceYes")}
                  </button>
                  <button type="button" className="settings-browse-btn" onClick={() => setConfirmingReplace(false)}>
                    {t("arcaPair.cancel")}
                  </button>
                </div>
              </>
            ) : (
              <div className="sync-join-form">
                <button type="button" className="settings-browse-btn" disabled={hubId === ""} onClick={() => void start("grant")}>
                  {t("arcaPair.swapGrantStart")}
                </button>
                {epochs.length > 0 && (
                  <button type="button" className="settings-browse-btn" disabled={hubId === ""} onClick={() => void askToReplace()}>
                    {t("arcaPair.swapReplaceStart")}
                  </button>
                )}
              </div>
            )}
          </>
        )}

        {view.shown && (
          <>
            <p className="settings-hint">{t(view.shown.what === "offerCode" ? offerCodeHint : fingerprintHint)}</p>
            <p className="sync-pairing-code">{view.shown.value}</p>
          </>
        )}

        {running && (
          <>
            {view.question === null && !view.shown && <p className="settings-hint">…</p>}
            {view.shown?.what === "offerCode" && <p className="settings-hint">{t("arcaPair.waiting")}</p>}

            {view.question === "choice" && (
              <>
                <p className="settings-hint">{t("arcaPair.choose")}</p>
                <ul>
                  {view.devices.map((device, index) => (
                    <li key={`${index}-${device}`}>
                      <button type="button" className="settings-browse-btn" onClick={() => answer({ kind: "picked", index })}>
                        {device}
                      </button>
                    </li>
                  ))}
                </ul>
              </>
            )}

            {(view.question === "code" || view.question === "fingerprint") && (
              <form className="sync-join-form" onSubmit={submit}>
                <label className="settings-hint" htmlFor="arca-pair-typed">
                  {fieldLabel}
                </label>
                <input
                  key={view.question}
                  id="arca-pair-typed"
                  type="text"
                  className="settings-input"
                  value={typed}
                  autoComplete="off"
                  autoCorrect="off"
                  autoCapitalize="off"
                  spellCheck={false}
                  autoFocus
                  onChange={(e) => {
                    // The native `input` event knows where the text came from; React's `onBeforeInput` does not (it is built from
                    // keypress and textInput). Text that was not typed is dropped, and React puts the field back as it was.
                    if (fieldIsTyped(e.nativeEvent as InputEvent)) setTyped(e.target.value);
                  }}
                  onPaste={(e) => e.preventDefault()}
                  onDrop={(e) => e.preventDefault()}
                />
                <button type="submit" className="settings-save-btn" disabled={typed.trim().length === 0}>
                  {t("arcaPair.confirm")}
                </button>
                <p className="settings-hint">{t("arcaPair.typeHint")}</p>
              </form>
            )}

            {committed ? (
              <p className="settings-hint">{t("arcaPair.swapWorking")}</p>
            ) : (
              <button type="button" className="settings-browse-btn" onClick={() => void invoke("arca_pair_cancel")}>
                {t("arcaPair.cancel")}
              </button>
            )}
          </>
        )}

        {result && <p className={result.ok ? "settings-success-banner" : "settings-error-banner"}>{result.text}</p>}
      </div>
    </section>
  );
}

export default ArcaPairSection;
