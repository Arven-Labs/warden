// The hint above the list of pending key epochs ("Newer key found") tells a device that sees a newer epoch to replace its key. That is wrong
// for a person whose OWN key change stopped half way: the newer epoch is the one this device published, the 24 words they wrote down
// finish it, and replacing the key or acknowledging the epoch would throw the change away. So the same hint, for everyone, ends with one
// conditional sentence that sends that person to the resume of the key change block (the label is read from `arca.rotationResume`, so
// the text cannot drift from the button). Run with `npm test`.

import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { en } from "../src/i18n/en.ts";
import { ptBR } from "../src/i18n/pt-BR.ts";

describe("arca.epochsHint: the sentence for a key change that stopped half way", () => {
  test("in English, it comes after the advice to replace the key and names the resume button by its real label", () => {
    const hint = en["arca.epochsHint"];
    const sentence = `If this device started a key change that did not finish, do not replace the key and do not acknowledge the epoch: finish it with the same 24 words, in the key change block (open "${en["arca.rotationResume"]}" if it is not open yet).`;
    const advice = `use “${en["arcaPair.swapReplaceStart"]}” to get the new key, and on the device that changed the key choose “${en["arcaPair.swapGrantStart"]}”.`;
    assert.ok(hint.includes(sentence), hint);
    assert.ok(hint.endsWith(sentence), hint);
    assert.ok(hint.includes(advice), hint);
    assert.ok(hint.indexOf(advice) < hint.indexOf(sentence), hint);
    assert.ok(!hint.includes("pair this device again"), hint);
  });

  test("in Portuguese, the same, with the labels of the Portuguese buttons", () => {
    const hint = ptBR["arca.epochsHint"];
    const sentence = `Se este dispositivo começou uma troca de chave que não terminou, não troque a chave e não reconheça a época: termine-a com as mesmas 24 palavras, no bloco da troca de chave (abra "${ptBR["arca.rotationResume"]}", se ainda não estiver aberto).`;
    const advice = `use “${ptBR["arcaPair.swapReplaceStart"]}” para receber a chave nova e, no dispositivo que trocou a chave, escolha “${ptBR["arcaPair.swapGrantStart"]}”.`;
    assert.ok(hint.includes(sentence), hint);
    assert.ok(hint.endsWith(sentence), hint);
    assert.ok(hint.includes(advice), hint);
    assert.ok(hint.indexOf(advice) < hint.indexOf(sentence), hint);
    assert.ok(!hint.includes("pareie este dispositivo de novo"), hint);
  });
});
