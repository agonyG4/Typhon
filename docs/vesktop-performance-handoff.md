# Handoff para o Claude — desempenho do Vesktop no Typhon

> Dated study, plan or qualification record. Results refer to the stated checkout and test conditions, not a current default or release guarantee. For current contracts see [documentation index](README.md).

Atualizado em 24 de novembro de 2026. O objetivo é encontrar a causa da cadência irregular do Vesktop no Typhon e verificar uma otimização no monitor real. A troca de canais também foi medida. O cenário principal é Wayland nativo, Vesktop focado e em janela, RTX 3060 Ti, saída 1920×1080 a 164,999 Hz e escala 1. Um ciclo físico dura aproximadamente 6,06 ms.

## Ponto de partida

- No comparativo original, o KWin 6.8.3 apresentou quadros de rolagem com intervalo mediano de **6,1 ms**. O Typhon ficou em **12,1 ms** nas duas rodadas originais e em **18,2 ms** nas três rodadas instrumentadas mais recentes. O Typhon voltou a **12,1 ms** em outro bloco de teste. Use as medições pareadas dentro de cada bloco.
- A rodada instrumentada mais recente aponta para um intervalo de **17,8–18,0 ms entre `SendBeginMainFrame` e o commit interno do Chromium**. Os tempos de composição observada no Typhon ficaram perto de **0,9 ms** e de composição até a fence perto de **1,5–1,6 ms**. As medições ainda deixam em aberto a contribuição do compositor para o agendamento anterior ao commit do cliente.
- As 123 rejeições registradas no trecho ativo das três capturas instrumentadas vieram do cálculo de uma janela de compatibilidade que o backend Atomic não consumia. O commit `42cf311c` elimina esse cálculo no caminho Atomic. A contagem anterior de alvos inviáveis incluía esse ruído.
- A captura registrou zero `gpu_buffer_release` correlacionados. O evento cobre a conclusão de um lease composto pelo reactor. Ainda falta identificar e medir o caminho pelo qual os pontos de liberação dos buffers do Vesktop progridem nesta configuração.

## Estado da máquina e do repositório

| Item | Estado verificado ao preparar o handoff |
|---|---|
| Checkout | `/home/agony/GitHub/Typhon`, `main` |
| Última correção de código | `42cf311c` (`fix(presentation): skip unused compatibility windows on Atomic`) |
| Compositor em uso | PID 113975, instância `oblivion-one-tty`, executável do checkout local |
| SHA-256 do compositor em uso | `98fbcecd6d7ffb5a480a9cfc356ec940fdb9f66d007ecfe60981e2252872afac`, com a instrumentação de `a5311c52` |
| SHA-256 do Release no Aether | `09a84a46ed375c7b28588ade36ef37de8eaa98270d04ca3c3fde2d8a388b5236`, já com `42cf311c` |
| Sessão | Triple buffering `auto`, worker KMS `auto` e ativo, held commits `immediate`, concessão de crédito `sustained`, render start `immediate` |
| Ajustes do usuário | Blur ligado, quatro atribuições, arquivo original restaurado byte a byte. AlwaysAnimate restaurado. Vesktop iniciado normalmente em Wayland, sem porta CDP de diagnóstico |

Existe também uma instância headless separada, `zen-resize-diag`. A captura desta investigação usa `oblivion-one-tty`. O Release em disco com `42cf311c` ainda precisa ser carregado numa sessão real para confirmar que as rejeições de compatibilidade desaparecem. Confira `/proc/PID/exe` depois do restart. O lançador padrão usa `target/release/oblivion-one` no checkout, a menos que receba uma substituição explícita.

## Metodologia e leitura dos dados

- O script CDP injeta seis gestos de rolagem com direções alternadas por rodada, usando velocidade 550 e até 800 px por gesto. As rodadas recentes usam `VBENCH_RESET_SCROLL=1` para começar perto do fim da conversa. O histórico carregado pode aumentar durante o teste. Os JSONs registram viewport, foco e extensão de rolagem.
- **Latência da rolagem** é o tempo de `EventLatency` para atualizações que carregam `display_trace_id`. **Cadência** é o intervalo entre timestamps de apresentações únicas dentro de cada gesto. Vários eventos de rolagem podem aparecer no mesmo quadro. O relatório de cadência usa os quadros únicos.
- **Troca de canal** mede do clique sintético até a primeira mensagem do canal de destino entrar no DOM. O script também registra o callback de clique e o primeiro `requestAnimationFrame` após detectar as mensagens. O tempo até o DOM inclui trabalho do aplicativo e espera por dados.
- A entrada sintética começa dentro do Chromium. Latência física do mouse ao painel exigiria outra medição. `SendBeginMainFrameToCommit` mede um intervalo na pipeline do Chromium e pode incluir esperas além de CPU executando instruções.
- As execuções de troca de canal usadas para comparação têm tracing pesado desativado. Uma captura anterior com `devtools.timeline` mostrou forte interferência. Use os arquivos `*-quiet-channels.json` para o A/B Typhon–KDE.

## Comparativo original Typhon × KDE

Mesmo aplicativo, perfil, par de canais, resolução, escala e monitor a 165 Hz. A área interna era 1626×941 no Typhon e 1614×919 no KDE. Foram duas rodadas de seis gestos e 36 trocas de canal por compositor. O SHA do executável da primeira sessão Typhon foi deixado sem registro.

| Medida | Typhon | KWin 6.8.3 |
|---|---:|---:|
| Intervalo mediano entre quadros de rolagem | 12,09–12,12 ms | 6,08–6,09 ms |
| Intervalo p95 entre quadros, por rodada | 18,19–24,25 ms | 12,20–12,22 ms |
| Gesto até apresentação, mediana por rodada | 30,46–36,26 ms | 30,34–36,18 ms |
| Gesto até apresentação, p95 por rodada | 42,56–66,42 ms | 42,27–42,42 ms |
| Clique até DOM, mediana A → B | 76,65 ms | 72,00 ms |
| Clique até DOM, mediana B → A | 195,00 ms | 105,95 ms |
| Clique até DOM, p95 das 36 trocas | 206,6 ms | 113,8 ms |

A diferença mais estável foi a cadência durante o movimento. A latência mediana do gesto foi parecida. A diferença na troca de canal se concentrou em um sentido. Calcule as medianas por direção a partir dos valores pares e ímpares em `runs`. O p50 agregado gravado pelo script usa o método de posto mais próximo. Com 18 amostras por direção e dois grupos bem separados, esse p50 cai no limite do grupo rápido.

## Experimentos no Typhon antes da instrumentação nova

Os testes de buffering, backend do aplicativo e blur rodaram no PID 91218 com o Release de SHA-256 `a845088dd0c6f40318d8f334352277675e8c62a64b547ca8bc44e3509208cefb`. O binário do checkout e o build Aether então tinham o mesmo hash.

| Experimento | Resultado e limites |
|---|---|
| Triple buffering `auto → off → force → auto` | Latência mediana 42,49–42,55 ms, p95 54,59–54,67 ms e intervalo mediano 18,18 ms. O trace confirmou crédito 1 em `off` e crédito 2 em `force`. Duas rodadas com tracing nativo desligado ficaram no mesmo patamar. |
| Wayland nativo × XWayland no Typhon | Na mesma geometria 1626×941, XWayland reduziu a latência mediana de aproximadamente 42,5 ms para 38,67–38,75 ms e o p95 de aproximadamente 54,6 ms para 50,56–50,81 ms. A cadência permaneceu em aproximadamente 18,2 ms. O Vesktop voltou para Wayland nativo. |
| Movimento reduzido via CDP | No A/B/A a 1638×963, a mediana caiu de 48,41–48,52 ms para 42,42 ms e voltou ao patamar anterior. Cadência mediana de 18,2 ms. A flag de lançamento `--force-prefers-reduced-motion` ativou a preferência no aplicativo, mas as duas rodadas ficaram perto de 48,5 ms na mediana. A configuração normal foi restaurada. |
| AlwaysAnimate temporariamente desligado | Na geometria 1638×963, as duas rodadas ficaram em 42,47–42,51 ms de mediana e 18,18 ms entre quadros. Os p99 de 78,8 e 97,1 ms e a variação entre rodadas limitam a conclusão. O plugin original foi restaurado e a geometria voltou a 1626×941. |

### Captura Wayland e compositor na mesma rodada

No bloco `tune-wire`, foram correlacionados **490 quadros de rolagem do Chromium com os respectivos registros `wp_presentation`**. Todos coincidiram com um pageflip nativo dentro de 500 µs. Houve 671 apresentações Wayland dessa superfície no intervalo. A cadência das apresentações que receberam conteúdo de rolagem foi de 18,18 ms na mediana.

Para esses quadros de rolagem, o commit Wayland → frame callback ficou em **1,33 ms** na mediana, o commit Wayland → apresentação ficou em **6,23 ms**, e o intervalo entre commits Wayland associados ficou em **17,74 ms**. A associação entre relógios da mensagem do cliente e de apresentação usou o menor atraso observado na entrega do feedback. Trate commit → apresentação como estimativa. No Chromium, `RendererCompositorQueueingDelay` foi **5,92 ms** p50, `SendBeginMainFrameToCommit` foi **17,20 ms** p50 e envio do frame Chromium → apresentação foi **11,76 ms** p50. Cada valor é uma mediana independente.

O log Wayland mostrou que o cliente usou `wp_linux_drm_syncobj_surface_v1` com pontos de acquire e release. O log registra pedidos e eventos do protocolo. A sinalização de uma timeline DRM ocorre por outro caminho e precisa de observação própria.

### Blur desligado → ligado, na mesma sessão

O desligamento foi global, passando de quatro atribuições ativas para zero. Foram duas rodadas de seis gestos e 16 trocas de canal por condição. O blur foi religado e o arquivo original restaurado.

| Medida | Sem blur | Com blur |
|---|---:|---:|
| Latência mediana da rolagem | 42,58–42,62 ms | 30,44–30,51 ms |
| Latência p95 da rolagem | 60,46–60,73 ms | 42,46–42,54 ms |
| Intervalo mediano entre quadros | 18,18–18,22 ms | 12,09–12,10 ms |
| Tempo médio de CPU do Typhon por quadro | 0,187–0,192 ms | 0,834–0,837 ms |
| `SendBeginMainFrameToCommit`, p50 | 19,84–20,13 ms | 9,89–10,21 ms |
| Clique até DOM, p50/p95 | 86,0 / 153,8 ms | 87,7 / 162,2 ms |

Desligar o blur reduziu em aproximadamente **77%** o custo de CPU por quadro no bloco, enquanto a cadência piorou. O tempo da etapa principal do Chromium também mudou. A condição sem blur veio primeiro e a primeira rodada começou com menos histórico carregado. O estado de energia da GPU não foi registrado durante esse bloco. Para atribuir a diferença ao blur ou ao clock, repita com reversão, viewport e carga fixos e telemetria de GPU. A rodada instrumentada posterior, com blur ligado, também voltou a 18,2 ms.

## Revisão de código do KWin e mudanças no Typhon

- **Seleção de ciclo.** O KWin mantém o ciclo agendado ao atualizar a previsão para o mesmo quadro, usa limite de dois ciclos e antecipa a composição após inatividade prolongada. O Typhon atual também limita a previsão a dois ciclos e tem proteção de primeira composição após inatividade. O planejador Typhon pode adiar a oportunidade pelo piso de prontidão e substituir um alvo ultrapassado pela fila. A taxa de frames que chegam atrasados é medida em relação ao ciclo já escolhido. [RenderLoop do KWin](https://github.com/KDE/kwin/blob/v6.8.3/src/core/renderloop.cpp#L51) e [planejador do Typhon](../src/native_output/runtime/planner.rs).
- **Liberação de buffers.** O KWin associa uma fence de renderização ao ponto de liberação e transfere a fence para a timeline quando a última referência é liberada. O caminho instrumentado do Typhon observa a fence no reactor antes de completar o lease. O Typhon também tem caminhos de liberação no pageflip e de retry. Confirme qual caminho o Vesktop usa antes de mexer na ordem de liberação. [KWin](https://github.com/KDE/kwin/blob/v6.8.3/src/core/syncobjtimeline.cpp#L102) e [Typhon](../src/native_output/runtime/dmabuf_release.rs).
- **Deadline da fence.** Ambos usam `SYNC_IOC_SET_DEADLINE`. O worker KWin usa ciclo alvo menos a margem de segurança, enquanto o caminho composto fixo do Typhon manda o instante da apresentação. Um A/B deve observar o retorno do ioctl, a fence e os misses. [KWin](https://github.com/KDE/kwin/blob/v6.8.3/src/backends/drm/drm_commit_thread.cpp#L334) e [Typhon](../src/native_output/scanout/atomic_egl_gbm_transactions.rs).
- **Issue relevante.** O relato [KWin #521720](https://bugs.kde.org/show_bug.cgi?id=521720) descreve stutter em NVIDIA a 165 Hz associado a estado de energia em outro ambiente. Serve como hipótese para um experimento controlado nesta máquina.

| Commit | Mudança e validação |
|---|---|
| `a5311c52` | Adiciona `target_rejected`, eventos `render_started` e `render_completed` para quadros observados em READY, campos de identidade e de render em `frame_timing`, e `gpu_buffer_release` para leases compostos que o reactor completa. Passaram 187 testes focados, com 1 ignorado. Release no Aether e captura no monitor real. |
| `42cf311c` | Pula o planejamento de compatibilidade em `SubmitReady` no backend Atomic explícito, que usa a reserva do quadro READY. Passaram 136 testes focados, com 1 ignorado, e o Release no Aether passou no smoke de `--help`. A verificação no monitor ainda depende de carregar esse binário. |

`target_rejected` identifica o alvo por `output_id`, `target_clock_generation` e `target_sequence`. Pode ocorrer antes de existir transação. `transaction_id` correlaciona render, apresentação e lease GPU. `render_completed` representa a observação de READY pelo compositor. A fence representa o fim de trabalho da GPU quando a marca está disponível. A documentação do comando está em [docs/astreactl.md](astreactl.md).

### Captura ao vivo depois de `a5311c52`

Na mesma sessão, rodei `immediate → late → immediate` a 1626×941. Cada rodada fez seis gestos. O início tardio foi alternado pelo controle ao vivo. Depois da captura o modo `immediate` foi restaurado e o Vesktop voltou à inicialização normal.

| Rodada | Latência p50 / p95 | Intervalo p50 / p95 | `SendBeginMainFrameToCommit` p50 | Pageflips após alvo | Rejeições da janela de compatibilidade |
|---|---:|---:|---:|---:|---:|
| Imediato | 42,52 / 54,69 ms | 18,18 / 24,30 ms | 18,02 ms | 7 / 994 | 39 |
| Tardio | 42,58 / 54,69 ms | 18,18 / 24,29 ms | 17,83 ms | 15 / 934 | 30 |
| Imediato, repetição | 42,55 / 54,68 ms | 18,18 / 24,30 ms | 17,89 ms | 16 / 973 | 54 |

O A/B não mostrou ganho no modo tardio. Foram **38 apresentações após o alvo em 2.901 quadros compostos** no intervalo dos gestos. Todas as 123 rejeições nesse intervalo foram `ready_submit_window`. No código, esse cálculo usa a janela de compatibilidade, enquanto `submit_ready_frame` em Atomic lê a reserva própria do swapchain. O déficit mediano dessas janelas foi 0,21–0,25 ms. A captura já registrou `render_started`, `render_completed` e `frame_timing`. Foram gravados zero `gpu_buffer_release` nas três rodadas. A telemetria da GPU foi amostrada a cada 250 ms. As amostras dessas rodadas estavam em P3/P5. Essa frequência de amostragem não captura oscilações curtas por quadro.

## Como continuar

1. **Confirme a correção da contagem em TTY.** Carregue o Release do Aether construído com `42cf311c` e confirme o hash. Rode o mesmo teste com `start=immediate`, Wayland nativo e viewport 1626×941. Confirme que `ready_submit_window` da compatibilidade sumiu em Atomic e que os eventos de render e pageflip continuam presentes.
2. **Descubra por onde sai o release do Vesktop.** Use uma captura curta de `TYPHON_SURFACE_PIPELINE_TRACE=stream` com log no Aether. Filtre pelo surface do Vesktop e correlacione commit, último uso do buffer, sinalização da timeline ou fallback, próximo commit do cliente e pageflip. Se faltar origem na trilha atual, registre a origem no ponto que efetivamente completa o release. Priorize contagem e timestamps antes de propor transferir fences no estilo KWin. Verifique reúso do mesmo buffer com tokens distintos, supersessão, sessão suspensa e propriedade do scanout antes de alterar sincronização.
3. **Reproduza a diferença de cadência em condições pareadas.** Se possível, repita Typhon e KWin com viewport e início de rolagem iguais, uma janela de aquecimento, mesmas configurações de animação e coleta de clocks. Compare mediana e p95 da cadência e a fração de intervalos acima de um ciclo no Chromium. Faça a rodada de diagnóstico com trace e uma de controle leve. Para estudar blur, reverta a ordem dentro da mesma sessão.
4. **Teste um ajuste por vez.** O candidato de menor escopo no backend é comparar o hint da fence pelo horário da apresentação com o limite de conclusão do commit, se houver evidência de misses por fence. Preserve a proteção de `IN_FENCE_FD`, o ciclo do pageflip e o caminho para drivers sem suporte. Os testes de triple buffering e de início tardio já cobriram os controles globais. A métrica decisiva é a regularidade dos quadros do Vesktop, acompanhada de p95 da latência e misses físicos.

### Comandos e artefatos

Siga o `AGENTS.md`. Trabalhe na `main`, preserve alterações preexistentes, faça commits lógicos, use `rtk`, use o grafo Codebase Memory primeiro para descoberta estrutural e verifique a cobertura dos caminhos usados. O usuário pediu execução sem subagentes. O checkout fica em Home. Compilação, testes e saídas de diagnóstico ficam no diretório estável do Aether.

```bash
export CARGO_TARGET_DIR=/mnt/Aether/Desktop/GitHub/Typhon-target
export TMPDIR="$CARGO_TARGET_DIR/tmp"
rtk proxy realpath "$CARGO_TARGET_DIR"
rtk cargo build --release --locked --bin oblivion-one --bin astreactl
```

Para iniciar da TTY, preserve as opções habituais da sessão e selecione o binário explicitamente.

```bash
rtk proxy env OBLIVION_ONE_SOCKET=oblivion-one-tty \
    OBLIVION_ONE_BINARY=/mnt/Aether/Desktop/GitHub/Typhon-target/release/oblivion-one \
    /home/agony/GitHub/Typhon/bin/start-oblivion-one
```

Para capturar, use `presentation trace start` com caminho absoluto no Aether e pare a gravação com `presentation trace stop`. Os JSONs e a tabela de correlação usam os timestamps `CLOCK_MONOTONIC`. Para o script CDP, abra o Vesktop de diagnóstico no socket da sessão com `--ozone-platform=wayland --remote-debugging-port=19422`, confirme que a porta escuta só em loopback, abra a conversa testada e verifique foco e área interna. Ao terminar, feche a instância de diagnóstico e restaure o lançamento normal. Evite publicar o log bruto do cliente, canais ou dados da conta.

Com o Vesktop de diagnóstico já pronto, estes comandos geram uma rodada comparável. O argumento `_` é um preenchimento exigido pela interface atual do script de rolagem. Use um novo rótulo ao repetir a coleta e pare o trace mesmo se o script falhar.

```bash
diagnostics=/mnt/Aether/Desktop/GitHub/Typhon-target/diagnostics
ctl=/mnt/Aether/Desktop/GitHub/Typhon-target/release/astreactl
label=verify-atomic-window
trace="$diagnostics/vesktop-latency-$label.native.jsonl"

rtk proxy node "$diagnostics/vesktop-latency.mjs" probe
rtk proxy "$ctl" --instance oblivion-one-tty --json presentation trace start "$trace"
rtk proxy env VBENCH_RESET_SCROLL=1 node "$diagnostics/vesktop-latency.mjs" scroll _ "$label"
rtk proxy "$ctl" --instance oblivion-one-tty --json presentation trace stop
rtk proxy python "$diagnostics/vesktop-native-timing.py" "$trace"
```

O diretório de artefatos é `/mnt/Aether/Desktop/GitHub/Typhon-target/diagnostics`.

| Grupo | Arquivos ou prefixos |
|---|---|
| Automação reutilizável | `vesktop-latency.mjs` e `vesktop-native-timing.py` |
| A/B original | `vesktop-latency-typhon-*` e `vesktop-latency-kde-*`. Use `*-quiet-channels.json` para as trocas |
| Buffering, XWayland e efeitos do cliente | `vesktop-latency-tune-{auto,off,force,auto-recheck,quiet*,xwayland*,native-*,no-always-animate*}` |
| Correlação Wayland–Chromium–KMS | `vesktop-tune-wayland.log`, `vesktop-latency-tune-wire.native.jsonl` e `vesktop-latency-tune-wire-scroll.json` |
| Blur | `vesktop-latency-blur-*` e `vesktop-blur-original.json` |
| Sessão instrumentada | `vesktop-latency-instrumented-{immediate,late,immediate-repeat}*` com trace nativo, resumo Chromium e CSV de GPU |
| Código KWin consultado | `kwin-6.8.3/src`, arquivos selecionados da tag oficial |

## Continuação do Claude, 24 de novembro, após o reboot das 21:56

Compositor PID 1418, ainda com o binário `98fbcecd…` (sem `42cf311c`). Mesma conversa, Wayland nativo, viewport 1626×941, foco confirmado.

**Clock da GPU descartado.** Com o clock gráfico travado em 1800 MHz (`nvidia-smi -lgc 1800,1800`; memória em P3 5001 / P5 810 MHz), duas rodadas deram intervalo p50 **18,18 ms** e `SendBeginMainFrameToCommit` p50 **18,2–18,5 ms**. São os mesmos valores de antes, com a GPU a ~1,1 GHz. A CPU estava a ~4,0 GHz com EPP `performance`. Arquivos: `vesktop-latency-gpuclock-lgc1800-{1,2,threads}*`.

**O gargalo é a main thread do renderer.** Durante uma rodada, `CrRendererMain` do renderer usou 64% de CPU na janela de 14 s, que inclui as pausas entre gestos. O processo GPU do Chromium ficou em 39%. O Typhon somou ~11% em todas as threads (`vesktop-gpuclock-lgc1800-threads.txt`). Um trace de um gesto com `devtools.timeline` (`vesktop-mainthread-why.mjs`) mostrou:

- A rolagem é tratada na thread do compositor do Chromium: `provided_to_compositor_delta` cobre os 600 px e não há razões de main thread.
- Em 1.584 ms de trace, `ProxyMain::BeginMainFrame` ocupou 1.115 ms, dos quais **986 ms em `Layerize` (`PaintArtifactCompositor::Update`)**, cerca de 16 ms por main frame. Paint ficou em 66 ms e JS (`FunctionCall`) em 24 ms.
- Pausar os 10 `<video>` (GIFs) não mudou nada (`vesktop-videos.mjs`). O `LayerTree` tem 121 camadas, 48 com conteúdo. O DOM tem 9.456 elementos, 320 com `mask-image` e 381 com `clip-path`.

Os quadros de rolagem apresentados seguem a cadência dos main frames (3 vsyncs), não a do compositor do Chromium. O tempo do Typhon não está no caminho crítico: composição ~0,9 ms, e o release explícito sai no pageflip do quadro seguinte, enquanto os 3 buffers do Vesktop são reusados a cada ~54 ms. **Mexer no release ou no deadline da fence não deve mudar a cadência.**

**Pergunta em aberto, que decide tudo:** no KWin, a cadência de 6,08 ms vem de main frames mais baratos (`Layerize` < 6 ms) ou de quadros de impl desacoplados dos main frames? Os JSONs do KDE não têm `stageStats`. A variação 12 ↔ 18 ms entre blocos Typhon (blur on/off, histórico carregado) também é compatível com custo de conteúdo. Próximo passo: rodar `vesktop-mainthread-why.mjs 600` e `vesktop-latency.mjs scroll` na mesma conversa sob o Plasma. Se `Layerize` for igual lá, investigue por que o Chromium apresenta quadros de impl a cada vsync no KWin, comparando o `WAYLAND_DEBUG` do cliente: frame callbacks, presentation feedback e `wp_fifo`/`commit_timing`. Se `Layerize` for menor no KWin, procure a entrada que o Blink recebe de forma diferente (escala, espaço de cor, tamanho).

### Rodada pareada no KWin, mesma noite (resolve a pergunta em aberto)

Plasma no mesmo boot, KWin em `wayland-1`, Vesktop Wayland nativo, mesma conversa, viewport 1614×919, GPU em clocks automáticos (P5/P8). Arquivos: `vesktop-latency-kde-now-{1,2}*` e `vesktop-kde-now-{1,2}-threads.txt`.

| Medida (p50) | Typhon (lgc1800-1/2) | KWin (kde-now-1/2) |
|---|---:|---:|
| Intervalo entre quadros de rolagem | 18,18 / 18,18 ms | 18,19 / 18,18 ms |
| Intervalo p95 | 24,28 / 24,25 ms | 24,29 / 24,36 ms |
| Latência gesto → apresentação | 42,69 / 42,51 ms | 48,59 / 48,50 ms |
| Latência p95 | 60,64 / 54,62 ms | 60,72 / 60,66 ms |
| `SendBeginMainFrameToCommit` | 18,52 / 18,22 ms | 19,04 / 18,43 ms |
| `SubmitCompositorFrameToPresentationCompositorFrame` | 11,72 / 11,33 ms | 16,79 / 16,41 ms |
| CPU da main thread do renderer | 64,1% | 65,0 / 64,5% |
| CPU do compositor (processo) | ~11% (todas as threads) | 5,4% (`kwin_wayland`) |

`Layerize` no KWin: 876 ms em 1.646 ms de trace, o mesmo custo de ~16 ms por main frame.

**Conclusão.** Na mesma conversa e no mesmo estado, a cadência de 18,2 ms é igual nos dois compositores. Ela vem do custo de layerização do Blink no conteúdo atual do Discord. Os 6,08 ms do comparativo original refletem outro estado do conteúdo (170 quadros por gesto, contra ~75 agora), não diferença de compositor. A variação 12 ↔ 18 ms entre blocos Typhon segue a mesma explicação. Com a cadência igual, **o Typhon apresenta ~6 ms antes que o KWin**, tanto na mediana gesto → apresentação quanto em submit → apresentação. Não há correção de cadência a fazer no Typhon. A única diferença desfavorável é a CPU do compositor, ~2× a do KWin, já acompanhada em `cpu-vs-hyprland`. Os itens 2 a 4 de "Como continuar" deixam de ser necessários para a cadência. O item 1 (validar `42cf311c` ao vivo) continua válido por conta própria.

## Histórico anterior relevante

O relatório de outubro está em [wayland-ready-frame-callbacks.md](wayland-ready-frame-callbacks.md). A investigação anterior moveu callbacks para READY (`553d37fd`), adicionou diagnóstico de release (`7c73d0c5`), corrigiu histórico de dano e cache (`d38f1a00`, `30fa1ac6`), reparou a propriedade do ciclo de render (`121ef483`) e corrigiu a invalidação de blur estacionário (`85ff49c9`). Na coleta de outubro, os repaints parciais subiram de aproximadamente 4–7% para 65–66% e a CPU de render do compositor caiu de 1,70 para 1,32 ms nos recortes analisados. A latência mediana de rolagem seguiu perto de 24,4 ms. As condições dessas coletas são diferentes das de novembro. Preserve o histórico de idade dos buffers, as regras de dano e os fallbacks de sincronização ao testar ajustes.

Outros estudos locais: [comparativo de agendamento](frame-scheduling-study.md) e [auditoria de adoção do KWin](kwin-adoption-audit.md). As notas antigas de política e previsão precisam ser confrontadas com o código atual.
