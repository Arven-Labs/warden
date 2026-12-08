# Verificação por código e automação de fluxos

> Origem: vem do Anchor (`anchor/project/AUTOMACAO.md`, Sessão 156 de lá), adotado no Warden na Sessão 261 a pedido da sessão do
> Anchor, que relatou o que o Fabio disse: "prefiro seguir por código, não gosto de fazer essas coisas manualmente". O que ele não quer
> fazer à mão é basicamente **(1) conferir telas** e **(2) disparar passos de um fluxo**. Aqui o processo está adaptado às regras do Warden,
> que valem acima do que o doc de lá diz sobre ferramentas (CI em vez de build local, plan mode a cada item novo, código em inglês,
> editar com Edit/Write). Liga com P129 (nada de teste manual), P149 (CI) e P161 (esta adoção).

## 1. Regras de ouro
1. **Não devolver trabalho ao Fabio.** Nada de fechar uma fatia com "abra o app e confira a tela". Conferir é do Claude, por código; disparar
   passos é do fluxo.
2. **O que é manual por natureza fica dito uma vez, como limite**, não como tarefa nem como opção da lista de próximos passos (veja a seção 5).
3. **Respeitar as regras do Warden**: nada de `cargo`, `flutter` ou teste local (tudo no GitHub Actions, P149); plan mode antes de cada item
   novo; edição de código por Edit/Write para o diff ficar visível; código novo em inglês.

## 2. Parte A: conferir as telas por código
**Ideia**: o E2E de navegador fotografa as telas-chave com `snap(page, "nome")`; o CI sobe as fotos como artefato **sempre** (não só em
falha); o Claude baixa o artefato e **olha cada imagem** (a ferramenta de leitura mostra PNG). Teste de unidade e de fluxo não pega defeito
visual.

### 2.1 Como está montado no Warden
- `web/e2e/harness.mjs` tem o `snap(page, name, { focus })`: grava `<pasta>/<name>.png` (pasta de `WARDEN_E2E_SCREENS`, padrão
  `web/e2e-screens`, no `.gitignore`), rola o elemento `focus` para a vista antes (o que fica abaixo da dobra da janela sai de fora da foto),
  e **nunca derruba o teste**. `signIn(browser, hub, { colorScheme })` abre a página também no tema escuro.
- `web/e2e/screens.test.mjs` percorre as telas principais com dados inventados, em claro e escuro; os outros specs ganham `snap` onde há tela
  cheia.
- `.github/workflows/web-e2e.yml` constrói a página e o hub, instala o Chromium, roda `npm run test:e2e` e sobe `e2e-screens` com
  `if: always()`. Fica fora do `ci.yml` porque compila o hub e instala o navegador. Roda no push para a `main` e também em PR que toca os
  mesmos caminhos (Sessão 322); o `desktop-e2e.yml` idem.

### 2.2 Como olhar
1. `git push` e esperar o run (`gh run watch <id> --exit-status`).
2. `gh run download <run-id> -n web-e2e-screens -D <pasta nova e vazia do scratchpad>`.
3. Abrir cada PNG com a ferramenta de leitura e **procurar de verdade**: número estranho (`-0,00`, `NaN`, `undefined`), texto que descreve a
   coisa errada ou em idioma errado, jargão interno (nomes de campo, ids), falta de contraste no tema escuro, elemento cortado ou fora da
   dobra. Anotar, corrigir, fotografar de novo e conferir a nova foto.
4. Registrar no `SESSIONS.md` o que a conferência achou e o que foi corrigido.

### 2.3 Cuidados
- **Só dados inventados** nas fotos: o artefato é visível a quem tem acesso ao repositório. Nunca dados reais do Fabio.
- A foto é para o olho; a asserção continua sendo por texto/DOM.
- O desktop (Tauri) também se fotografa (P165, Sessão 265): `desktop/e2e` serve `desktop/dist` num navegador sem janela e troca o `invoke` do
  Tauri por um backend de mentira (`openApp` em `desktop/e2e/harness.mjs`, com dados inventados; `deferred()` segura os comandos que esperam o
  celular). Cobre Chat, Skills com a Galeria, Publicar e o QR do Sync, em claro e escuro; roda em `.github/workflows/desktop-e2e.yml`, sem
  Rust, e sobe o artefato `desktop-e2e-screens`. **Limite**: prova a tela e o que ela pede ao backend, não o Rust por trás dos comandos.
- O painel lateral da extensão também se fotografa e se dirige (Sessão de 2026-12-08): `extension/e2e` serve `extension/dist` num navegador sem
  janela e troca `chrome.runtime` por um background de mentira (`openPanel` em `extension/e2e/harness.mjs`; `send()` empurra o evento que o
  background mandaria). Cobre as 7 telas (conexão, chat, canais, skills, agentes, dispositivos, abas) e 5 jornadas (conectar, enviar, aprovar,
  chave de pareamento, idioma); roda em `.github/workflows/extension-e2e.yml` e sobe o artefato `extension-e2e-screens`. **Limite**: prova a
  tela e o que ela pede ao background (o `type` e os campos), não o service worker, o WebSocket nem o hub; o background falso aceita qualquer chave.

## 3. Parte B: automatizar fluxos
Nove regras, cada uma de algo que deu certo ou errado no Anchor (exemplo guia: estimar sozinho o rendimento do porquinho depois que o
extrato é revisto):
1. **Gatilho pelo estado dos dados, não pelo evento óbvio.** Perguntar "em que momento os dados que o passo precisa já estão completos?".
2. **Melhor esforço**: o passo automático nunca falha a ação do usuário; o erro vai para o log. Um teste cobre isso.
3. **Idempotente**: rodar de novo não duplica, e convive com a fonte exata do dado quando ela chega.
4. **O botão manual continua de reserva**, para forçar e refazer.
5. **Ligar sozinho só com um sinal confiável, e a marca precisa de três estados**: nulo = não decidido, 0 = desligado de propósito, >0 =
   ligado. Com dois estados, desligar era desfeito sozinho.
6. **O resultado passa pela revisão antes de gravar**: o automático cria *propostas*, não grava direto.
7. **Nada de rede em teste.**
8. **Mostrar o estado na tela** (um selo, uma frase com ligar/desligar): ninguém adivinha se está ligado.
9. **Validar o modelo com dados reais antes de construir**, quando o passo estima algo. Se não passar, não vale automatizar.

Nenhum fluxo novo entra sem plan mode e sem o Fabio aprovar. Os candidatos do Warden (P162 a P164) foram debatidos e ligados na Sessão 267:
- **P162, medir e comparar** (`measure-rss.yml`): toda segunda de manhã, compara o RSS com `scripts/rss-baseline.json` e, se algum cenário subir mais que o maior entre 10% e 5 MB, o job fica vermelho e abre ou comenta uma issue `rss` (regras 1, 8 e 9: o RSS varia 1 a 2%, o tempo não entra). A referência se atualiza num commit quando a mudança é de propósito.
- **P163, roteiro com modelo real** (`real-model.yml`): só por botão, com o segredo `WARDEN_EVAL_KEY` (a chave da OpenRouter, que só o Fabio cria) e `deepseek/deepseek-v4.1-flash` como modelo padrão; o resultado de cada teste vai ao resumo (regras 4 e 7).
  O resultado varia com o modelo (2, 3 e 4 de 4 em três rodadas), então um vermelho pede leitura do que o modelo fez antes de culpar o código.
- **P164 a, rascunho de release** (`release-notes.yml`, chamado pelo `build.yml`): as notas saem dos commits entre as tags e vão **só para um release em rascunho**; um publicado é recusado (regra 6).
- **P164 b, testes que falharam** (`ci.yml`): o resumo do run lista o nome e o pânico de cada teste que falhou; **nada é religado** (regras 2 e 3).

## 4. Ritual de cada fatia
1. Ler o `project/` (INDEX primeiro) e a memória. 2. Plan mode se for item novo. 3. Código e testes, **por Edit/Write**. 4. `git push` e **ler o
CI** (nunca compilar local). 5. Se a fatia tem tela: **baixar e olhar as fotos** (2.2). 6. Registrar no `SESSIONS.md` e no `PENDING.md`: o que foi
feito, como foi verificado, o que não foi.

## 5. O que continua manual por natureza (dito uma vez)
- Dado que só o Fabio tem: uma chave de API (o segredo do repositório), uma senha, uma decisão de gosto.
- Qualquer coisa que precise do celular dele com o TruthID de verdade (publicar no Arweave, o Sync com a carteira): o Claude entrega o fluxo
  testado com o celular de mentira e **diz o limite**.
- Rodar sobre os dados reais dele: o Claude entrega testado com dados inventados.
