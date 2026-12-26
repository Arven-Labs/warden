// The hint above the list of pending key epochs ("Newer key found") is the same for every cause (this device's own new key or swap stopped half
// way, another device's change, or a forged object). A person whose own new key stopped must not replace the key or acknowledge the epoch (that
// throws the change away), so their sentence comes FIRST, and the hint does not open by saying another device did it. The button labels are
// read from the catalog, so the text cannot drift from the buttons. Run with `npm test`.

import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { en } from "../src/i18n/en.ts";
import { ptBR } from "../src/i18n/pt-BR.ts";

describe("arca.epochsHint: the resume of a half-done key change comes before replacing the key", () => {
  test("in English, the whole hint, with the real labels of the buttons", () => {
    assert.equal(
      en["arca.epochsHint"],
      `There is a notice of a newer key for this vault. Syncing is stopped until you decide. If this device started making a new key and the change stopped half way, do not replace the key and do not acknowledge the epoch: finish it with the same 24 words, in the key change block (open "${en["arca.rotationResume"]}" if it is not open yet). If another device of yours or one you trust changed the key, use “${en["arcaPair.swapReplaceStart"]}” to get the new key, and on the device that changed the key choose “${en["arcaPair.swapGrantStart"]}”. If you do not recognise it, do not trust the notice: the epoch of an object is not authenticated, so anyone who holds the old key can forge one.`,
    );
  });

  test("in Portuguese, the same, with the labels of the Portuguese buttons", () => {
    assert.equal(
      ptBR["arca.epochsHint"],
      `Há um aviso de chave mais nova para este cofre. A sincronização está parada até você decidir. Se este dispositivo começou a criar uma chave nova e a troca parou no meio, não troque a chave e não reconheça a época: termine-a com as mesmas 24 palavras, no bloco da troca de chave (abra "${ptBR["arca.rotationResume"]}", se ainda não estiver aberto). Se quem trocou foi outro dispositivo seu ou de confiança, use “${ptBR["arcaPair.swapReplaceStart"]}” para receber a chave nova e, no dispositivo que trocou a chave, escolha “${ptBR["arcaPair.swapGrantStart"]}”. Se você não reconhece, não confie no aviso: a época de um objeto não é autenticada, então qualquer um que tenha a chave antiga pode forjar um.`,
    );
  });
});
