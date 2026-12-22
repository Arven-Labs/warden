# 0005: No ciclo da arca, o manifest sem os pais sai para o lado e o ciclo segue (P218)

**Data:** 2026-12-21. **Estado:** decidido pelo dono (seguir e errar no fim); a pasta de espera é escolha minha, tomada na revisão. Área de sincronização cifrada (AGENTS.md §4).

## Contexto
Um hub que esconde um manifest do meio deixa o anterior sem nenhum filho presente. Ele vira ponta, a fusão fica sem ancestral comum e o que foi apagado volta (T15). Reproduzido no ciclo comum no run `50952091215`. A troca de chave já recusava isso (warden#674).

## Decisão
Depois do `pull`, e antes de qualquer leitura das pontas, o manifest da chave atual com um pai ausente (e os descendentes) sai da réplica para `arca-incomplete/`. O ciclo junta, aplica e envia o resto e só então devolve o erro. Antes do `pull` seguinte o que esperava volta, e não é baixado de novo. Nunca sai o que se alcança do manifest da pasta ou do último aceito, e nada sai quando não dá para julgar (um manifest estragado na réplica, ou um desses dois ausente). O manifest que o hub lista e não entrega também só vira erro no fim do ciclo (decisão do dono).

## Alternativas
- **Parar o ciclo com erro, sem juntar:** escolhida primeiro e trocada depois da auditoria do plano: o aparelho deixava de enviar as próprias edições e a troca de chave era recusada ou perdia dados.
- **Deixar o manifest incompleto na réplica, sem juntar:** ele vira uma segunda ponta, e a troca de chave recusa duas pontas.
- **Apagar em vez de mover:** foi a primeira implementação. Uma falha de rede no meio do primeiro `pull` jogava fora os descendentes do que faltou, a cada ciclo.
- **Lista de lacunas toleradas em arquivo:** legitimava um manifest sem pai já plantado.

## Consequências
- O ciclo com lacuna termina em erro: o app não mostra o resumo do que mudou naquela rodada.
- Uma lacuna que ninguém tem deixa um aparelho novo recebendo o erro e sem o que veio depois dela, até alguém trocar a chave.
- Um aparelho que perde um manifest já aceito, sem o hub devolver, ainda pode juntar sem ancestral comum (limite registrado no PENDING).
- `arca-incomplete/` guarda manifests cifrados, como a réplica, e é apagada na troca de chave do pareamento.
