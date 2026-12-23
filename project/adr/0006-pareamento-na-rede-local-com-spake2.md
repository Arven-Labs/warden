# 0006: O pareamento entre dois Wardens usa SPAKE2 com confirmação de chave (P226)

**Data:** 2026-12-23. **Estado:** aprovado pelo dono. Área de criptografia (AGENTS.md §4).

## Contexto
No pareamento pela rede local, um Warden mostra um código (de 8 caracteres até este ADR, hoje de 12) e o outro, onde o código é digitado, varre a rede atrás dele e recebe a chave do cofre. A prova do código era um HMAC fixo, mandado em claro a cada endereço e porta varridos. Daí três ataques de quem está na mesma rede (lidos no código; os dois primeiros reproduzidos em teste):
1. repetir a prova com a própria chave ECIES e receber a chave do cofre;
2. responder primeiro, sem saber o código, e fazer o aparelho novo adotar uma chave do atacante;
3. quebrar o código por força bruta fora da rede, a partir da prova.

## Decisão
O código é a senha de um PAKE (SPAKE2, crate `spake2` 0.4.0): nada que passa pela rede permite testar um palpite fora dela, e cada troca testa um código só.

- Quadros: `Hello{v:2, pakeA, joinerEciesPub}`, `Challenge{v, pakeB, hostConfirm}`, `Confirm{joinerConfirm}`, `KeyMaterial{v, payloadB64, mac}`, `Ack{ok, ackMac}`.
- Identidades fixas (`warden-pairing-v2/joiner`, lado A, e `/host`, lado B). Transcript com o tamanho de cada campo na frente: rótulo, versão, `pakeA`, `pakeB`, chave ECIES de quem entra.
- Quatro chaves por HKDF, uma por uso. O crate deixa a confirmação de chave por conta de quem o usa (o modelo é o da RFC 9382 §3.3 e §4). O host confirma primeiro, e por isso as chaves das duas direções são diferentes.
- O ECIES continua por baixo do MAC, como segunda camada.
- O aparelho novo valida tudo antes do `Ack` autenticado; o host só diz que pareou com ele.
- Host: prazo total por conexão (5 s), até 16 conexões ao mesmo tempo, quadro de no máximo 16 KiB.
- Um Warden antigo que chega com o código certo encerra a sessão: a prova dele pode ter sido ouvida e é quebrável. Com o código errado, é só descartado. Nenhuma prova antiga é aceita.
- O aparelho novo exige o código inteiro (12 caracteres do alfabeto) antes de varrer. O erro cita a versão, porque quem copia 8 caracteres está diante de um Warden antigo.
- **O código da rede local tem 12 caracteres** (decisão do dono, 2026-12-23; a conta está abaixo). O pareamento de bot (`warden-bootstrap/src/bot_pairing.rs`) segue com 8.
- Depois de uma falha, desktop e celular escondem o código (pode estar exposto) e oferecem gerar outro. A web e a CLI já permitiam recomeçar.

## Por que 12 caracteres
Um atacante ativo pode impedir o alarme do aparelho antigo: a varredura antiga para na primeira resposta `keyMaterial` (e aborta numa resposta malformada), então quem responde antes do host recebe a prova e encerra a varredura. Depois ele descobre o código, enquanto o host o mostra, e entra pelo protocolo novo. O aparelho antigo não confere o tamanho e manda a prova do código longo (lido no código da versão antiga), então o tamanho vale mesmo quando o alarme não dispara.

**A prova antiga depende só do código** (sal, info e contexto são fixos, e não dá para mudá-los: quem a manda é o aparelho antigo). Então há duas formas de quebrá-la.

Força bruta dentro dos 300 s:

| Código | Combinações (31^n) | 1 GPU, códigos uniformes | 1 GPU, na melhor ordem | 100 GPUs, na melhor ordem |
|---|---|---|---|---|
| 8 | cerca de 8,5e11 | cerca de 77% | cerca de 81% | na prática, certa |
| 10 | cerca de 8,2e14 | cerca de 0,08% | cerca de 0,15% | cerca de 11% |
| 12 | cerca de 7,9e17 | cerca de 0,00008% | cerca de 0,0002% | cerca de 0,018% |

A "melhor ordem" vem de um viés do gerador: ele usa `byte % 31`, e 8 dos 31 símbolos saem com 9/256, os outros com 8/256. É anterior a este ADR e vale também para o código do bot.

Tabela calculada antes, uma vez, que serve contra qualquer Warden (conta do `adversarial-reviewer` para uma rainbow table simples, cerca de 56% de chance por tabela; mais tabelas aumentam):

| Código | Preparo | Disco | Na hora |
|---|---|---|---|
| 10 | cerca de 4,3 dias de 1 GPU | cerca de 130 GB | cerca de 2 s de GPU, mais as leituras |
| 12 | cerca de 4.100 dias de 1 GPU (41 dias de 100) | cerca de 42 TB | cerca de 20 s de GPU, mais as leituras |

**Doze caracteres encarecem a tabela, mas não a impedem.** O dono escolheu 12 sabendo disso.

Premissas de todas as contas, **não medidas**: 22 GH/s de SHA-256 numa RTX 4090 (valor de memória do `security-auditor`) e cerca de 10 compressões por palpite. O custo da tabela em GPU não foi testado: só o método, com código de 3 caracteres. Vale só enquanto houver aparelho desatualizado em uso; entre dois aparelhos novos não há prova para quebrar.

## Alternativas
- **Argon2 sobre a prova antiga, sem biblioteca:** protocolo nosso, e a força bruta só fica mais cara.
- **Comparar uma impressão digital nas duas telas, como na arca:** muda todas as telas e depende de a pessoa conferir.
- **AES-GCM com a chave do SPAKE2 no lugar de ECIES mais MAC:** mais curto; o ECIES fica porque o crate não é auditado.
- **Limite de tentativas:** viraria negação de serviço fácil. São 31^12 códigos (cerca de 7,9e17) e cada tentativa pela rede testa um.

## Consequências e limites
- Um Warden com o protocolo novo não pareia com um antigo, em nenhum dos dois sentidos. O antigo continua vulnerável ao host falso até ser atualizado.
- O alarme do aparelho antigo só dispara se o `Hello` dele chegar ao host, e um atacante ativo pode impedir que chegue (ver "Por que 12 caracteres"; achado do `security-auditor` no warden#802, encadeamento não executado). O tamanho do código reduz o risco, não o zera.
- Quem está na rede ainda pode ocupar as 16 vagas: nega o serviço, não leva a chave.
- `spake2` 0.4.0 não tem auditoria independente e **não é** a RFC 9382: o transcript interno é o do python-spake2, M e N são outros e não há checagem de subgrupo nem multiplicação pelo cofator (pela análise do `security-auditor`, isso não dá mais de uma tentativa por troca). Os segredos não são apagados da memória.
- `curve25519-dalek` 4.x, que o crate exige, tem o aviso RUSTSEC-2026-0620 sem correção nessa linha (correção só na 5). Segundo o `security-auditor`, o código afetado (AVX-512) só compila com rustc nightly, que o repo não usa. Um `cargo audit` vai acusá-lo. **Aceito pelo dono.** Rever quando houver `spake2` sobre o dalek 5.
- Um `Ack` perdido deixa o aparelho novo pareado e o host mostrando o tempo esgotado (como antes).
- O `Ack` sai antes de o aparelho novo gravar a chave: se a gravação for recusada ou falhar, o host já disse que pareou (como antes).
- O prazo de 300 s de quem entra só é conferido entre uma varredura e outra: máquinas que atendem e ficam mudas alongam a varredura, e o erro pode sair depois do prazo (demora, sem vazamento).
- No desktop, o alarme só aparece se a tela Sync continuar aberta (o evento é ouvido por ela).

## O que foi verificado
Vetor independente do transcript, das chaves e dos MACs em `project/vetores/pairing_v2.py` (o CI não o roda; o SPAKE2 em si não é refeito lá). Não testado com dois aparelhos.
