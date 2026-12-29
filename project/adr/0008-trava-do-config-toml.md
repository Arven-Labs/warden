# 0008: Trava do `config.toml` e conferência antes de gravar (P236)

**Data:** 2026-12-28. **Estado:** a trava vale para toda gravação (warden#1088); a conferência antes de gravar vale para a tela do hub (warden#1101); `update_config` (ler e gravar juntos sob a trava) vale para o hub, ferramentas de agente, comandos de escrita do `warden-server`, assistentes interativos da CLI, `warden bots link`, curadores/publicadores e comandos do desktop (warden#1113, #1130, #1137, #1150, #1159). Restam como exceções os gravadores citados nas Consequências (`apply_bundle`, `import_instance`, `restore_members`, `users purge` e a exportação de instância).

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
8. **Quem lê, decide e grava chama `update_config(path, required, fecho)`** (`warden-bootstrap`): toma a `ConfigLock`, lê a config (com o arquivo de chaves), aplica o fecho e grava com `save_config_locked`. `required = true` (comando com `--config` explícito) recusa um arquivo ausente antes de tomar a trava, sem criar pasta nem `config.lock`; `required = false` cria a config vazia como antes. Qualquer outra recusa ainda toma a trava antes e pode deixar `config.lock` criado.

## Descartado

- Segurar a trava da leitura até o fim do religamento: pararia o login e a CLI, e o hub não pode segurar a trava através de um `.await`.
- Uma função `update_config(path, fecho)` para todos os gravadores num PR só: grande demais para revisar; entrou em fatias (warden#1101, #1113, #1130, #1137).

## Consequências

- Quem salva na tela enquanto outro grava recebe `conflict` e precisa recarregar.
- A conferência só protege contra quem também pega a trava. Um editor de texto, um Warden antigo ou um sistema sem trava ainda entram entre a conferência e a escrita.
- Publicadores e curadores mandam a lista inteira, sem versão de base: a conferência cobre só o intervalo dentro do pedido.
- Exceções ao que está acima: `apply_bundle`, `import_instance` e `restore_members` seguram a trava enquanto copiam dados, sem teto de tempo; `users purge` segura a trava durante o `remove_dir_all` dos dados do membro, sem teto de tempo, e apaga os dados antes de salvar o config (item (6) do P236); `apply_bundle` grava o arquivo direto, sem `rename`; a exportação apaga o `config.lock` do pacote que ela mesma gerou.
- Os limites estão no P236 do `PENDING.md`.
