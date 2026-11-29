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
1. **Nos três comandos de argumento livre, um argumento com 12 ou mais tokens (separados por espaço) nunca vai ao histórico de linhas e nunca é repetido em cartão ou erro**, seja qual for o conteúdo. A regra olha o tamanho, não as palavras, então cobre typo, aspas, vírgula seguida de espaço, BOM e ZWSP colados a uma palavra **desde que as palavras continuem separadas por espaço** (corrigido em 2026-11-29, ver "Atualização" abaixo). Usa o mesmo limiar numérico de `may_hold_a_phrase` (`PHRASE_LINE_TOKENS`, 12), mas conta só o argumento.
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

## Atualização (2026-11-29): o que o código de warden#319 mostrou
Decisão do dono, depois da auditoria do #319. Fatos lidos em `commands.rs` (`has_long_free_argument`) e conferidos pela revisão e por 6 mutações:
- **O que conta é o argumento, sem o prefixo.** `/folder`: os tokens do caminho. `/combos add <id> <membros...>`: só os **membros** (o id não conta). `/skills attach <skill> <arquivo> <fonte...>`: só a **fonte**. Logo o piso efetivo é "12 tokens do argumento", ou seja, até 11 palavras visíveis **mais** o prefixo passam (por exemplo `/combos add <id>` com 11 membros). A frase "reaproveita o limiar de `may_hold_a_phrase`" da decisão 1 valia só para o número; aquela regra contava a linha toda.
- **Palavras coladas sem espaço NÃO são cobertas.** A contagem usa `split_whitespace`, então 24 palavras unidas por vírgula, hífen ou ZWSP **sem espaço** são 1 token e passam (histórico em claro, e o cartão de erro repete o argumento). O texto da decisão 1 dizia que a regra cobre vírgula; isso só vale **com** espaço. **Risco aceito pelo dono** (alternativas: contar por letras, que bloqueia caminhos profundos, ou somar um teto de 64 caracteres, que bloqueia caminhos longos legítimos). Um teste de caracterização (`characterization_24_words_glued_with_no_space_...`) fixa o limite.
- **Cartão.** A linha longa vai ao cartão fixo `arca.phrase_in_chat`, que diz "parece a frase de 24 palavras" e não diz que o comando não rodou: impreciso para um argumento longo que não é frase (por exemplo `/combos add` com 12 ou mais provedores, que `check_combos` aceita). Registrado como aberto; sem texto novo nesta decisão.
- **Provas por mutação** (nomes lidos no log de cada run): `>` no lugar de `>=` (6 testes), limiar 11 (5), `keep_in_history` sem a regra (4), `classify_line` sem a regra (2), `refused_a_phrase |= true` (2), `/skills attach` fora da regra (5). **Sem prova individual:** o laço do REPL despachar o cartão e dar `continue` (só `classify_line` é testado).

## Atualização (2026-11-29, rodada 15): o cartão agora diz que nada rodou
Decisão do dono, texto aprovado por ele. Fatos lidos no código mesclado (warden#328, `57c01af8`) e conferidos pela revisão:
- **O item "Cartão" acima deixou de valer.** `arca.phrase_in_chat` (`i18n/en.rs` e `i18n/pt_br.rs`, linha 396) diz agora "Nothing was run" / "Nada foi executado", mantém "não foi enviada ao modelo", "não foi guardada no histórico de linhas" e "não aparece aqui", e dá dois conselhos: para a frase, `/arca rotate` ou `/arca rotate resume`; para um comando, rodá-lo de novo com menos de 12 palavras no argumento. O texto vale para a frase pura e para o comando longo; só `interactive.rs` (ramo `BlockedPhrase`) usa a chave, e o `run_plain` segue com `plain.phrase_blocked`.
- **O número 12 do texto é literal.** Um teste liga o "12" ao limiar: com 11 palavras no argumento os três comandos passam por `classify_line`, com 12 caem em `BlockedPhrase`. O limiar em si (`PHRASE_LINE_TOKENS`, `commands.rs`) continua privado, e um teste não pega a mudança do limiar sem mudar o texto.
- **O conselho "menos de 12 palavras" tem um custo que não foi decidido:** `/combos add` com 12 ou mais provedores, que `check_combos` aceita, não se cria pelo CLI (fica só o arquivo de configuração ou o desktop), e o conselho não aponta a saída. Quem fatiar uma frase em pedaços de 11 palavras passa pelo piso; é o mesmo risco já aceito das palavras coladas.
- **Provas por mutação** (nomes lidos no log completo, base congelada): sem "and is not shown here" no EN, e sem "e não aparece aqui" no PT, cada uma derrubou só o teste novo do cartão (`the_blocked_card_says_nothing_was_run_and_tells_a_command_to_run_again_with_fewer_than_12_words`). **Não verificado individualmente:** o amarre do 11 e do 12 ao limiar (qualquer mutação do limiar derruba também os testes vizinhos); a ordem das frases dentro do cartão (`contains`); a largura do cartão num terminal pequeno.
- **Segue sem prova** o laço do REPL despachar o cartão e dar `continue` (`interactive.rs`): o laço roda sobre `CliTerminal` fixo no stdout e na entrada do TTY, e testá-lo pede um refator do terminal ou um teste com pty (dependência nova). Decisão do dono: registrar como "ligação sem prova".
