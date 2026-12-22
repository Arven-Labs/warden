// P-49 — what the rotation screen says when a rotation call fails. A RESUME (the person typed the 24 words of a key) may follow an
// attempt that already published the new manifest, so its refusals must not say "nothing was changed" or "the key was discarded": they
// say that nothing was written by THIS attempt, and that the 24 words stay valid. But the same screen also gets the errors of the
// phrase itself (not 24 valid words), which say nothing about an earlier attempt, and the "newer epoch" that proves the phrase is NOT
// the published one. Run with `npm test`.

import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { en } from "../src/i18n/en.ts";
import { ptBR } from "../src/i18n/pt-BR.ts";
import { failureOf, failureView } from "../src/lib/arcaRotation.ts";

const refused = { partial: false, message: "this attempt wrote nothing: x", newerEpoch: false, unknown: false };
const newer = { partial: false, message: "a newer key epoch is already stored", newerEpoch: true, unknown: false };
const stopped = { partial: true, message: "the key was not rotated: disk full", newerEpoch: false, unknown: false };

describe("a resume that was refused", () => {
  test("says that nothing was written by this attempt and keeps the 24 words valid, in English", () => {
    const text = en["arca.rotationResumeNotWritten"];
    assert.ok(text, "the key exists");
    assert.match(text, /this attempt/);
    assert.match(text, /earlier attempt/);
    assert.match(text, /24 words/);
    assert.match(text, /\{message\}/);
    assert.doesNotMatch(text, /discarded/);
  });

  test("says it in Portuguese too", () => {
    const text = ptBR["arca.rotationResumeNotWritten"];
    assert.ok(text, "the key exists");
    assert.match(text, /nesta tentativa/);
    assert.match(text, /tentativa anterior/);
    assert.match(text, /24 palavras/);
    assert.match(text, /\{message\}/);
    assert.doesNotMatch(text, /descartada/);
  });

  test("a newer epoch on a resume says the phrase MAY not be the one of the change that stopped (a forged object causes the same error), never that an earlier attempt published it", () => {
    const text = en["arca.rotationResumeNewerEpoch"];
    assert.ok(text, "the key exists");
    assert.match(text, /may not be the ones of the change that stopped/);
    assert.match(text, /forged object of a newer epoch causes the same error/);
    assert.match(text, /24 words/);
    assert.match(text, /\{message\}/);
    assert.doesNotMatch(text, /earlier attempt/);
    assert.doesNotMatch(text, /are not those of the change/);
    const textPt = ptBR["arca.rotationResumeNewerEpoch"];
    assert.ok(textPt, "the key exists");
    assert.match(textPt, /podem não ser as da troca que parou/);
    assert.match(textPt, /objeto forjado de uma época mais nova causa o mesmo erro/);
    assert.match(textPt, /24 palavras/);
    assert.doesNotMatch(textPt, /tentativa anterior/);
    assert.doesNotMatch(textPt, /não são as da troca/);
  });

  test("a newer epoch gives the advice in the order of the engine: replace the key if you trust it, look at the pending epochs and only then acknowledge if you do not recognise it", () => {
    for (const [text, trust, unknown, look, then] of [
      [en["arca.rotationResumeNewerEpoch"], `use “${en["arcaPair.swapReplaceStart"]}” on this device, and on the device that changed the key choose “${en["arcaPair.swapGrantStart"]}”.`, "If you do not recognise it", "look at the pending key changes first", "only then accept them"],
      [ptBR["arca.rotationResumeNewerEpoch"], `use “${ptBR["arcaPair.swapReplaceStart"]}” neste dispositivo e, no dispositivo que trocou a chave, escolha “${ptBR["arcaPair.swapGrantStart"]}”.`, "Se você não reconhece a troca", "veja primeiro as trocas de chave pendentes", "só então aceite-as"],
    ]) {
      const at = (needle) => {
        assert.ok(text.includes(needle), `${needle}: ${text}`);
        return text.indexOf(needle);
      };
      assert.ok(at(trust) < at(unknown), text);
      assert.ok(at(unknown) < at(look), text);
      assert.ok(at(look) < at(then), text);
    }
  });
});

describe("failureView: which text and which step after a failure", () => {
  test("a stop that may have written something goes to the resume with the same 24 words, wherever it came from", () => {
    for (const step of ["shown", "resume"]) {
      assert.deepEqual(failureView(step, "confirm", stopped), { next: "resume", key: "arca.rotationPartial" }, step);
    }
  });

  test("a refusal of a key that was just made drops it and starts again, with the plain text", () => {
    assert.deepEqual(failureView("shown", "confirm", refused), { next: "reset", key: "arca.rotationFailed" });
    assert.deepEqual(failureView("shown", "confirm", newer), { next: "reset", key: "arca.rotationFailed" });
  });

  test("a refusal of the confirm of a resume keeps the words and talks about THIS attempt", () => {
    assert.deepEqual(failureView("resume", "confirm", refused), { next: "keep", key: "arca.rotationResumeNotWritten" });
  });

  test("a newer epoch on a resume has its own text", () => {
    assert.deepEqual(failureView("resume", "confirm", newer), { next: "keep", key: "arca.rotationResumeNewerEpoch" });
  });

  test("an error the backend did not give (a plain string from the confirm: a broken channel, a panic) may have written something: it is a stop, never 'not changed'", () => {
    // The same rule as the phone: the unknown on a confirm is a stop, the words are kept and the resume opens.
    const unknown = failureOf("channel closed");
    assert.equal(unknown.unknown, true);
    for (const step of ["shown", "resume"]) {
      assert.deepEqual(failureView(step, "confirm", unknown), { next: "resume", key: "arca.rotationPartial" }, step);
    }
    // an answer the backend gave is not unknown, even a refusal
    assert.deepEqual(failureView("shown", "confirm", refused), { next: "reset", key: "arca.rotationFailed" });
  });

  test("the errors of the phrase itself (not 24 valid words, not in arca mode) are not about an earlier attempt", () => {
    // `arca_rotation_resume` rejects with plain strings: nothing was published by anyone, so the neutral text is the right one.
    const phrase = failureOf("that is not a valid 24-word phrase");
    assert.deepEqual(failureView("resume", "resume", phrase), { next: "keep", key: "arca.rotationFailed" });
    assert.deepEqual(failureView("resume", "resume", refused), { next: "keep", key: "arca.rotationFailed" });
  });

  test("every text it can point to exists in both languages with the {message} it fills", () => {
    const keys = new Set();
    for (const step of ["shown", "resume"]) {
      for (const phase of ["resume", "confirm"]) {
        for (const failure of [refused, newer, stopped]) keys.add(failureView(step, phase, failure).key);
      }
    }
    for (const key of keys) {
      assert.ok(en[key] && ptBR[key], key);
      assert.match(en[key], /\{message\}/, key);
      assert.match(ptBR[key], /\{message\}/, key);
    }
  });
});

describe("failureOf", () => {
  test("reads what arca_rotation_confirm rejects with", () => {
    assert.deepEqual(failureOf({ partial: true, message: "m", newerEpoch: false }), { partial: true, message: "m", newerEpoch: false, nothingToResume: false, unknown: false });
    assert.deepEqual(failureOf({ partial: false, message: "m", newerEpoch: true }), { partial: false, message: "m", newerEpoch: true, nothingToResume: false, unknown: false });
    assert.deepEqual(failureOf({ partial: false, message: "m", newerEpoch: false, nothingToResume: true }), { partial: false, message: "m", newerEpoch: false, nothingToResume: true, unknown: false });
  });

  test("a plain string is not nothing-written: it is an answer the backend did not give, and it says so", () => {
    assert.deepEqual(failureOf("no rotation was started"), { partial: false, message: "no rotation was started", newerEpoch: false, nothingToResume: false, unknown: true });
  });

  test("anything that is not literally true is false in the flags, so a malformed object never opens the resume by itself", () => {
    assert.deepEqual(failureOf({ partial: "true", message: "m", newerEpoch: 1, nothingToResume: "true" }), { partial: false, message: "m", newerEpoch: false, nothingToResume: false, unknown: false });
  });
});

// Warden ADR 0004: nothing was published, so a resume has nothing to finish and a key just made that failed before publishing is void.
describe("nothing to resume (nothing was published)", () => {
  const nothing = { partial: false, message: "this is a resume, but no manifest of the next key epoch is in this device's local store", newerEpoch: false, nothingToResume: true, unknown: false };

  test("on a resume the words are dropped and the text does NOT say that an earlier attempt may have published the key", () => {
    assert.deepEqual(failureView("resume", "confirm", nothing), { next: "reset", key: "arca.rotationNothingToResume" });
    for (const [text, bad] of [[en["arca.rotationNothingToResume"], /earlier attempt|keep the 24 words/i], [ptBR["arca.rotationNothingToResume"], /tentativa anterior|guarde as 24 palavras/i]]) {
      assert.doesNotMatch(text, bad);
    }
  });

  test("on a key just made that failed before publishing it is void: start again with a text that says so", () => {
    assert.deepEqual(failureView("shown", "confirm", nothing), { next: "reset", key: "arca.rotationNothingPublished" });
    assert.match(en["arca.rotationNothingPublished"], /discarded/);
    assert.match(ptBR["arca.rotationNothingPublished"], /descartada/);
  });

  test("the way out is the buttons the block has, in both languages: replace the key, cancel the interrupted change, change the key", () => {
    assert.ok(en["arca.rotationNothingToResume"].includes(`keep them, sync, and when the newer key shows up use “${en["arcaPair.swapReplaceStart"]}”.`), en["arca.rotationNothingToResume"]);
    assert.doesNotMatch(en["arca.rotationNothingToResume"], /pair this device/);
    assert.ok(en["arca.rotationNothingToResume"].toLowerCase().includes(en["arca.rotationCancelHalfDone"].toLowerCase()), "it names the cancel button");
    assert.ok(ptBR["arca.rotationNothingToResume"].includes("a troca interrompida") && ptBR["arca.rotationCancelHalfDone"].includes("a troca interrompida"), "it names the cancel button");
    // A phrase of a change that already finished (an old paper) lands here too: the text must not claim that nothing was ever published.
    assert.doesNotMatch(en["arca.rotationNothingToResume"], /nothing was published/i);
    assert.doesNotMatch(ptBR["arca.rotationNothingToResume"], /nada foi publicado/i);
    assert.match(en["arca.rotationNothingToResume"], new RegExp(en["arca.rotationStart"]));
    assert.ok(ptBR["arca.rotationNothingToResume"].includes(`guarde-as, sincronize e, quando aparecer a chave mais nova, use “${ptBR["arcaPair.swapReplaceStart"]}”.`), ptBR["arca.rotationNothingToResume"]);
    assert.doesNotMatch(ptBR["arca.rotationNothingToResume"], /pareie este dispositivo/);
    assert.match(ptBR["arca.rotationNothingToResume"], new RegExp(ptBR["arca.rotationStart"]));
    assert.match(en["arca.rotationNothingPublished"], new RegExp(en["arca.rotationStart"]));
    assert.match(ptBR["arca.rotationNothingPublished"], new RegExp(ptBR["arca.rotationStart"]));
  });

  test("a stop (partial) still wins over it, and the texts keep the {message} they fill", () => {
    assert.deepEqual(failureView("resume", "confirm", { ...nothing, partial: true }), { next: "resume", key: "arca.rotationPartial" });
    for (const key of ["arca.rotationNothingToResume", "arca.rotationNothingPublished"]) {
      assert.match(en[key], /\{message\}/, key);
      assert.match(ptBR[key], /\{message\}/, key);
    }
  });
});
