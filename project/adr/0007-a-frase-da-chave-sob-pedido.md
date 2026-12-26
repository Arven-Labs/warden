# 0007: A frase de 24 palavras da chave do cofre, sob pedido (P225)

**Data:** 2026-12-26. **Estado:** PR 1 (mostrar, na CLI) feito; restaurar, desktop e celular pendentes.

## Contexto

Não havia como restaurar o cofre da arca só com as 24 palavras, e elas só apareciam na troca de chave: quem nunca trocou não as tinha. A arca (ADR 0004 dela) previa mostrá-las uma vez, na criação da chave; o Warden nunca fez isso.

## Decisão (do dono)

1. **Primeiro, ver a frase:** `/arca phrase` na CLI, sob pedido, com aviso e confirmação. Vale para cofres novos e antigos.
2. **Depois, restaurar** (PR 2). Sem outro aparelho não há código de ponta: a restauração **avisa e segue**.
3. A frase só é mostrada se a chave deste aparelho é a em uso, até onde ele sabe. Recusa: sem modo arca; âncora de pareamento pendente; marca de troca ilegível ou de época posterior; manifest da época seguinte no armazenamento local; época de outro aparelho pendente; armazenamento que não se lê. Também recusa quando a saída não é um terminal.

Descartado: mostrar ao ligar o modo arca (não alcança quem já ligou); exigir o código de ponta na restauração (muda a cada envio, quase ninguém o teria).

## Consequências

- Quem pega o terminal aberto lê a frase com um "y" (já podia ler `sync_secrets.json`).
- A frase é a chave em outra escrita: não se revoga sem trocar a chave, e a troca não protege o que já foi gravado.
- Os limites estão no P225 do `PENDING.md`.
