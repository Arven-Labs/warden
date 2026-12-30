// P220 (9a) — a device that already has a key cannot "pair again" (the pairing refuses it): what gets it the new key is the key swap,
// with one button on each device. The texts name those buttons, read from the dictionary so a rename cannot leave them behind, and so do
// the errors of the Rust core that the desktop shows raw. Run with `npm test`.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, test } from "node:test";
import { en } from "../src/i18n/en.ts";
import { ptBR } from "../src/i18n/pt-BR.ts";

const rust = (file) => readFileSync(new URL(`../../crates/warden-sync/src/${file}`, import.meta.url), "utf8").split("#[cfg(test)]\nmod tests")[0];
const times = (text, needle) => text.split(needle).length - 1;

describe("the warning before changing the key", () => {
  test("says each other device gets the new key, here and there, in English", () => {
    const text = en["arca.rotationConfirmWarning"];
    assert.ok(text.includes(`until each one gets the new key (“${en["arcaPair.swapGrantStart"]}” here, “${en["arcaPair.swapReplaceStart"]}” there).`), text);
    assert.doesNotMatch(text, /pair them again/);
  });

  test("says it in Portuguese too", () => {
    const text = ptBR["arca.rotationConfirmWarning"];
    assert.ok(text.includes(`até cada um receber a chave nova (“${ptBR["arcaPair.swapGrantStart"]}” aqui, “${ptBR["arcaPair.swapReplaceStart"]}” lá).`), text);
    assert.doesNotMatch(text, /parear de novo/);
  });
});

describe("the hint of the key change block", () => {
  test("names the two buttons and no longer says the hand-over is only in the command line", () => {
    for (const [dict, here, there, stale] of [[en, "here", "there", /command line/], [ptBR, "aqui", "lá", /linha de comando/]]) {
      const text = dict["arca.rotationHint"];
      assert.ok(text.endsWith(`(“${dict["arcaPair.swapGrantStart"]}” ${here}, “${dict["arcaPair.swapReplaceStart"]}” ${there}).`), text);
      assert.doesNotMatch(text, stale);
    }
  });
});

describe("the confirmation of an acknowledge", () => {
  test("says the notice and the swap come back if the other device publishes again, and promises no pairing", () => {
    assert.ok(en["arca.epochsAckConfirm"].includes("this device stays behind, on the old key. If the other device publishes again with the newer key, the notice comes back, syncing stops again and replacing the key is offered again."), en["arca.epochsAckConfirm"]);
    assert.doesNotMatch(en["arca.epochsAckConfirm"], /pair it again|only if a still newer/);
    assert.ok(ptBR["arca.epochsAckConfirm"].includes("este dispositivo fica para trás, na chave velha. Se o outro dispositivo publicar de novo com a chave nova, o aviso volta, a sincronização para outra vez e a troca volta a ser oferecida."), ptBR["arca.epochsAckConfirm"]);
    assert.doesNotMatch(ptBR["arca.epochsAckConfirm"], /pareá-lo de novo|ainda mais nova/);
  });
});

describe("\"nothing newer to swap to\" in the CLI and the desktop", () => {
  const source = (path) => readFileSync(new URL(`../../${path}`, import.meta.url), "utf8");

  // The command only reads what this device already synced: a change of key made a moment ago shows up after a sync HERE.
  test("says to sync here first, and that an acknowledged notice comes back only with a new publication of the newer key", () => {
    const english = "notice you already acknowledged is not offered again; if the other device publishes again with the newer key, the next";
    for (const [path, sentence] of [
      ["desktop/src-tauri/src/arca_pair_cmds.rs", `(if the other device changed the key recently, sync here first; a ${english} sync offers it again)`],
      ["crates/warden-cli/src/i18n/en.rs", `If the other device changed the key recently, run /arca sync here first. A ${english} /arca sync offers it again.`],
      ["crates/warden-cli/src/i18n/pt_br.rs", "Se o outro dispositivo trocou a chave há pouco, rode /arca sync aqui primeiro. Um aviso que você já reconheceu não é oferecido de novo; se o outro dispositivo publicar de novo com a chave nova, o próximo /arca sync o oferece outra vez."],
    ]) {
      const text = source(path);
      assert.equal(times(text, sentence), 1, path);
      assert.doesNotMatch(text, /epoch you already acknowledged|Uma época que você já reconheceu/, path);
    }
  });
});

describe("the errors of the Rust core name the desktop buttons as they are written", () => {
  // `arca_sync.rs` has three (the cycle's, `heads`', and the first cycle with an anchor, P215 PR 3), `arca_rotation.rs` one.
  for (const [file, count] of [["arca_sync.rs", 3], ["arca_rotation.rs", 1]]) {
    test(file, () => {
      const source = rust(file);
      for (const key of ["arcaPair.swapReplaceStart", "arcaPair.swapGrantStart"]) {
        assert.equal(times(source, `\\"${en[key]}\\"`), count, `${key} in ${file}`);
      }
    });
  }
});
