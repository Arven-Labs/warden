# 0004: A retomada da troca de chave aceita qualquer frase BIP-39 válida (I4 do P-49)

**Data:** 2026-11-29. **Estado:** proposto, **decisão do dono pendente**. Este ADR só decide o desenho; nenhum código muda com ele. Área de chaves (AGENTS.md §4): o código seria PR próprio, com confirmação.

## Contexto
`PendingRotation::from_phrase` (`crates/warden-sync/src/arca_rotation.rs:154`) transforma as 24 palavras digitadas em `VaultKey` conferindo só o checksum BIP-39, e `confirm_detailed` não compara a chave com nada na retomada (`positions` vazio). `arca_rotate_to` (`arca_sync.rs:296`) então chama `begin_epoch` com essa chave e grava `sync_secrets.json` por último (ADR 0002 do Warden).

Uma frase de 24 palavras carrega 8 bits de checksum, então uma palavra trocada ao digitar ainda passa no checksum em cerca de 1 de 256 tentativas. Nesse caso a retomada **rotaciona o cofre para uma chave que a pessoa não tem no papel**. Esse é o risco: perda de acesso aos outros dispositivos e a qualquer dispositivo novo, sem erro nenhum na tela.

O que o código já faz (lido, não executado):
- `no_manifest_of_the_next_epoch` (`arca_sync.rs:1092`) lê **no store local** os cabeçalhos dos manifests e diz se já existe algum da época seguinte. O cabeçalho não precisa da chave.
- Se uma tentativa anterior **já publicou** o manifest da época nova, o `begin_epoch` o adota; a hipótese é que uma chave diferente é recusada (`NewerEpoch`, cujo texto já diz "these 24 words may not be the ones…"). **Não medi isso**: é a premissa a conferir.
- Se a tentativa anterior parou **antes** de publicar, nada do cofre está cifrado com a chave que a pessoa tem no papel, e a retomada com a frase errada vira uma rotação nova para a chave errada.
- Não li nenhum caminho de produto que ofereça "trocar para uma frase que eu já tenho" (a Sessão 144 também não); o doc de `from_phrase` só admite que isso é possível pelo CLI.

## Opções
1. **Aceitar e documentar.** Custo zero; o risco é 1/256 por erro de digitação, só no caso "parou antes de publicar". Não protege.
2. **Guardar uma impressão da chave-alvo** (hash com rótulo de domínio, truncado) quando a rotação é gerada, e conferi-la na retomada. Protege os dois casos, mas cria campo novo em `sync_secrets.json` (o struct não tem `deny_unknown_fields`, binário antigo o ignora), é decisão de armazenamento de cripto, e não cobre quem rotaciona para uma frase que já tinha (exigiria atalho explícito).
3. **Na retomada, sem manifest da época nova no store local, recusar** e mandar a pessoa usar "Trocar a chave" (que gera a frase e pede 3 palavras de volta). Sem estado novo: reaproveita `no_manifest_of_the_next_epoch`. Retomar só faz sentido quando existe algo a terminar; sem manifest publicado não há nada, e uma tentativa nova é inofensiva. Custo: perde "rotacionar para frase que já tenho" (sem caminho de produto que eu tenha lido) e muda o `warden-sync`, o desktop, o CLI e o celular de uma vez, com o `Remedy` e os textos novos (codegen do celular no seu PC).
4. **Pedir 3 palavras de volta na retomada** (como na criação): **descartada**. A pessoa já digitou as 24; redigitar 3 delas prova que ela as tem, não que são as da tentativa anterior.

## Recomendação
**Medir primeiro, depois decidir; provisoriamente, a opção 3.** Ela fecha o caso que sobra sem guardar nada de novo. A medição é um teste no CI (PR rascunho): resume com outra frase válida (a) depois de publicar o manifest da época nova e (b) antes de publicar, e registra o erro de cada caso. Se (a) **não** for recusado, o risco é maior do que este ADR descreve e a opção 2 volta à mesa.

## Consequências
- Sem mudança de código enquanto o dono não escolher.
- A opção 3 muda o contrato da retomada nos três clientes de uma vez; a T4 (Sessão 144) deixou a pergunta do token como está, e esta mudança não a reabre.
- A opção 2 mexe em formato de arquivo de chaves: ADR próprio e auditoria de segurança.

## Não validado
A recusa da chave errada com manifest publicado (hipótese); que nenhum caminho de produto ofereça rotação para frase já existente (só li o doc de `from_phrase`); a chance de 1/256, que vale para uma entrada aleatória e não para um erro de digitação típico.
