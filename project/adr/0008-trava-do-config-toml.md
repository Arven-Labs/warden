# 0008: Trava do `config.toml` e conferência antes de gravar (P236)

**Data:** 2026-12-28. **Estado:** a trava vale para toda gravação (warden#1088); a conferência antes de gravar vale para a tela do hub (warden#1101). Os outros gravadores estão no P236.

## Contexto

Vários processos gravam `config.toml` e `config.secrets.toml` (hub, CLI, desktop, sync, ferramentas de agente). Sem coordenação, os dois arquivos podiam sair de gravadores diferentes, e uma gravação feita de uma leitura velha apagava a mais nova: um membro removido, uma senha ou uma chave podia voltar.

## Decisão

1. **Um arquivo de trava separado, `config.lock`** (`ConfigLock`, em `warden-sync`). A trava não pode ficar no próprio `config.toml`, porque a gravação troca o arquivo por `rename` e a trava ficaria no arquivo antigo. Ninguém apaga o `config.lock`.
2. **Só na escrita, nunca durante o religamento do hub**, e nunca através de um `.await`. Espera de 10 s.
3. **Grava sem trava só onde o sistema não tem trava de arquivo** (`Unsupported`). Qualquer outro erro recusa.
4. **Ordem das travas:** `settings_lock` do hub, depois `SyncLock` ou `bot_pairing.lock`, e `config.lock` por último.
5. **A trava não resolve leitura velha.** Quem lê, decide e grava precisa conferir, já com a trava, que os **dois** arquivos ainda são os que leu, e recusar se não forem. A tela do hub lê o arquivo de chaves antes de carregar a config, e compara bytes.
6. **Desfazer também é gravar.** O rollback só desfaz se o disco ainda tem o que aquela gravação escreveu.
7. **A versão devolvida à tela é a do que foi gravado**, não a do disco depois do religamento.

## Descartado

- Segurar a trava da leitura até o fim do religamento: pararia o login e a CLI, e o hub não pode segurar a trava através de um `.await`.
- Uma função `update_config(path, fecho)` para todos os gravadores num PR só: grande demais para revisar. Fica para as próximas fatias.

## Consequências

- Quem salva na tela enquanto outro grava recebe `conflict` e precisa recarregar.
- A conferência só protege contra quem também pega a trava. Um editor de texto, um Warden antigo ou um sistema sem trava ainda entram entre a conferência e a escrita.
- Publicadores e curadores mandam a lista inteira, sem versão de base: a conferência cobre só o intervalo dentro do pedido.
- Exceções ao que está acima: `apply_bundle`, `import_instance` e `restore_members` seguram a trava enquanto copiam dados, sem teto de tempo; `apply_bundle` grava o arquivo direto, sem `rename`; a exportação apaga o `config.lock` do pacote que ela mesma gerou.
- Os limites estão no P236 do `PENDING.md`.
