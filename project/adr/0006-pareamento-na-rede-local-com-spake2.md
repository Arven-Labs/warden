# 0006: O pareamento entre dois Wardens usa SPAKE2 com confirmação de chave (P226)

**Data:** 2026-12-23. **Estado:** aprovado pelo dono. Área de criptografia (AGENTS.md §4).

## Contexto
No pareamento pela rede local, um Warden mostra um código de 8 caracteres e o outro, onde o código é digitado, varre a rede atrás dele e recebe a chave do cofre. A prova do código era um HMAC fixo, mandado em claro a cada endereço e porta varridos. Daí três ataques de quem está na mesma rede (lidos no código; os dois primeiros reproduzidos em teste):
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
- O aparelho novo exige o código inteiro (8 caracteres do alfabeto) antes de varrer.

## Alternativas
- **Argon2 sobre a prova antiga, sem biblioteca:** protocolo nosso, e a força bruta só fica mais cara.
- **Comparar uma impressão digital nas duas telas, como na arca:** muda todas as telas e depende de a pessoa conferir.
- **AES-GCM com a chave do SPAKE2 no lugar de ECIES mais MAC:** mais curto; o ECIES fica porque o crate não é auditado.
- **Limite de tentativas:** viraria negação de serviço fácil. São 31^8 códigos (cerca de 8,5e11) e cada tentativa pela rede testa um.

## Consequências e limites
- Um Warden com o protocolo novo não pareia com um antigo, em nenhum dos dois sentidos. O antigo continua vulnerável ao host falso até ser atualizado.
- O alarme do aparelho antigo só dispara se o `Hello` dele chegar ao host, e **um atacante ativo pode impedir que chegue**: a varredura antiga para na primeira resposta `keyMaterial` (e aborta numa resposta malformada), então quem responde antes do host recebe a prova e encerra a varredura. Ele pode então quebrar o código enquanto o host o mostra e entrar pelo protocolo novo. Vale só enquanto houver aparelho desatualizado em uso (achado do `security-auditor` no warden#802; o encadeamento não foi executado). **Em aberto, decisão do dono:** código mais longo ou aceitar.
- Quem está na rede ainda pode ocupar as 16 vagas: nega o serviço, não leva a chave.
- `spake2` 0.4.0 não tem auditoria independente e **não é** a RFC 9382: o transcript interno é o do python-spake2, M e N são outros e não há checagem de subgrupo nem multiplicação pelo cofator (pela análise do `security-auditor`, isso não dá mais de uma tentativa por troca). Os segredos não são apagados da memória.
- `curve25519-dalek` 4.x, que o crate exige, tem o aviso RUSTSEC-2026-0620 sem correção nessa linha (correção só na 5). Segundo o `security-auditor`, o código afetado (AVX-512) só compila com rustc nightly, que o repo não usa. Um `cargo audit` vai acusá-lo. **Aceito pelo dono.** Rever quando houver `spake2` sobre o dalek 5.
- Um `Ack` perdido deixa o aparelho novo pareado e o host mostrando o tempo esgotado (como antes).
- O `Ack` sai antes de o aparelho novo gravar a chave: se a gravação for recusada ou falhar, o host já disse que pareou (como antes).
- O prazo de 300 s de quem entra só é conferido entre uma varredura e outra: máquinas que atendem e ficam mudas alongam a varredura, e o erro pode sair depois do prazo (demora, sem vazamento).
- No desktop e no celular, depois da falha o botão de mostrar o código não volta sem sair da tela, e o código queimado continua exibido. **Em aberto, decisão do dono.**

## O que foi verificado
Vetor independente do transcript, das chaves e dos MACs em `project/vetores/pairing_v2.py` (o CI não o roda; o SPAKE2 em si não é refeito lá). Não testado com dois aparelhos.
