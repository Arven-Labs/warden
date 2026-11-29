# 0003: Argumento longo de comando livre nunca vai ao histórico nem ao cartão

**Data:** 2026-11-29

## Contexto
A frase de recuperação (24 palavras BIP-39 da `vault_key`, arca ADR 0004) é um segredo: quem a tem abre o cofre. O CLI protege a frase **perfeita** (24 palavras da lista inglesa, checksum válido): `commands::is_bare_phrase`, e `is_phrase_line` para `/folder <frase>` (warden#242 e #304). A auditoria do #304 mostrou que a proteção por conteúdo falha no erro mais provável de uma frase real: um typo, aspas, vírgula, BOM ou ZWSP tornam a linha "não frase", e ela segue para o histórico em claro (`save_history`) e, em `/folder` e `/skills attach`, para o cartão de erro, que repete o argumento. Uma frase com 1 erro expõe 23 das 24 palavras.

Fatos do código (lidos em 2026-11-29, não executados):
- Só três comandos aceitam "o resto da linha" como argumento: `/folder` (`commands.rs:145`), `/combos add` (`:167`) e `/skills attach` (`:188-189`).
- `may_hold_a_phrase` (`commands.rs:248`) já usa uma regra por tamanho (12 ou mais tokens, ou 64 ou mais caracteres), mas só para linhas que o parser **recusa**; "comando reconhecido nunca conta".
- A lista das 2048 palavras não está no CLI: o `arca-core` a usa por dentro (crate `bip39`, `recovery.rs:7`) e só expõe `from_phrase`; no Warden, `PendingRotation::from_phrase` devolve só `BadPhrase`, sem distinguir palavra desconhecida de checksum errado.

Decisões do dono em 2026-11-29. Este ADR **só decide**: o código vira PR próprio, com testes e mutações.

## Decisão
1. **Nos três comandos de argumento livre, um argumento com 12 ou mais tokens (separados por espaço) nunca vai ao histórico de linhas e nunca é repetido em cartão ou erro**, seja qual for o conteúdo. A regra olha o tamanho, não as palavras, então cobre typo, aspas, vírgula, BOM e ZWSP de uma vez. Reaproveita o limiar de 12 tokens de `may_hold_a_phrase`.
2. **A frase perfeita continua tratada como hoje** (`is_phrase_line`, cartão fixo `arca.phrase_in_chat`, linha antiga apagada no `load_history`). A regra nova é um **piso adicional**, não substitui essa.
3. **Fora desta decisão, por escolha do dono: chat do REPL e `run_plain`.** Uma frase deformada digitada como chat, ou `/folder <frase>` no laço simples (stdin sem TTY), continua indo ao modelo. É **risco aceito e registrado**, não resolvido.

## Alternativas
- **Não fazer nada (só a frase perfeita):** descartada. O typo é o acidente mais provável e deixa quase todas as palavras num arquivo em claro.
- **Heurística por conteúdo (quase todas as palavras na lista BIP-39):** descartada por ora. Exige dependência direta nova no CLI (`bip39` já está no `Cargo.lock` por `arca-core`, mas seria direta; pede aprovação, `padrao/dependencias-novas.md`), tem falso positivo **não medido** (a lista é de palavras comuns do inglês; não medi quantas palavras de uma linha de chat comum caem nela) e cobre menos contra BOM e ZWSP colados às palavras. Reabrir se o chat vier a ser guardado.

## Consequências
- **Custo de reverter: baixo** (uma função e seus testes).
- Um argumento legítimo com 12 ou mais palavras num desses três comandos perde o histórico e o eco. Na prática não existe: caminhos e ids não têm 12 tokens separados por espaço.
- **Não verificado:** que não exista outro comando que o parser aceite com 12 ou mais tokens (o `grep` de `@ ..` e `join(" ")` mostra só os três; o parser inteiro não foi lido).
- **O que a regra não cobre:** um segredo curto, uma frase de 11 palavras ou menos, e o chat. O texto do aviso `plain.phrase_blocked` diz "nem depois de /arca", que pode sugerir que essas linhas são bloqueadas no laço simples; elas não são (decisão 3).
- A implementação deve provar, por mutação, o limiar (11 tokens passa, 12 não) e que o argumento não aparece no cartão de `/skills attach` (`interactive.rs` ~3265, `skills.read_failed`).
