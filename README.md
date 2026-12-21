# `muse-cowork-rs`

Cliente desktop nativo em Rust (`eframe`/`egui` + `tokio`) para orquestrar o CLI `muse serve` (Meta Muse Code) via JSON-RPC 2.0 (MSP) por stdin/stdout, com servidor MCP de **Computer Use** (tela + mouse/teclado) embutido no mesmo binario (`--mcp-screen`).

## Como compilar e rodar

### Windows
Requisitos:
- Rust (toolchain MSVC estavel)
- `git` no `PATH` (para isolamento opcional em `git worktree`; o botao "Remover worktree da sessao" apaga a pasta e o branch, e o git recusa se houver alteracoes nao salvas)
- `muse.exe` no `PATH` ou caminho informado em **Configuracoes** na UI

```powershell
cargo build
cargo build --release
cargo run
```

Para executar o servidor MCP de Computer Use diretamente por stdio:
```powershell
cargo run -- --mcp-screen --level observe
```

> **Nota Windows (`windows_subsystem`)**: propositalmente **nao** usamos `#![windows_subsystem = "windows"]` em release para que o modo `--mcp-screen` mantenha `stdin`/`stdout` funcionais quando invocado por `muse serve` como processo filho stdio. Por isso o binario e console-subsystem e o Windows abre uma janela preta de console junto do app — e o app a esconde na largada (`GetConsoleWindow` + `ShowWindow(SW_HIDE)`, em `src/main.rs`): na GUI, sempre; no modo `--mcp-screen`, so quando o `stdin` vem por pipe (ou seja, quando o host o lancou). Rodando o MCP a mao num terminal, o console e do usuario e nao se mexe nele. O console continua anexado, entao `eprintln!` segue funcionando; so a janela some da tela. A janela pode piscar por um instante antes do hide, porque ele so acontece depois que o processo comeca a rodar.

### Ubuntu / Debian Linux
Instale as bibliotecas de sistema necessarias para `eframe`/`egui`, `xcap` (captura de tela) e `enigo` (mouse/teclado):

```bash
sudo apt update
sudo apt install -y \
  build-essential pkg-config \
  libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libxkbcommon-dev libxdo-dev libxtst-dev libx11-dev libxrandr-dev \
  libdbus-1-dev libpipewire-0.3-dev libclang-dev
```

Depois compile e execute:
```bash
cargo build --release
cargo run --release
```

O programa `muse` precisa estar no `PATH` (ou o caminho vai em Configuracoes). Para o Computer Use, entre numa sessao **X11** ("Ubuntu on Xorg"): o `enigo` precisa de `DISPLAY`, e o Wayland puro limita captura e clique (ver abaixo). Ainda nao foi compilado nem testado no Linux.

## A interface

- **Barra lateral:** marca, seletor de projeto com o botao **Abrir…** (escolhe uma pasta pelo seletor do sistema; o ultimo projeto volta na proxima abertura), busca, botao **+ Nova sessao** e a lista de sessoes **agrupada por projeto**: o projeto escolhido vem primeiro, aberto e com um ponto azul, e clicar no nome de outro o escolhe. Cada sessao mostra so a primeira linha do titulo (ate 50 caracteres, completo no hover) e, com o botao direito, **Copiar ID** e **Remover da lista** (o host nao apaga sessao; a oculta fica guardada na configuracao, ate 500). O app conecta sozinho ao abrir (e tenta de novo se o host cair); em Configuracoes da para apontar o `muse` e testar. No rodape ficam **Configuracoes** e o estado do host. Abaixo do seletor, o caminho do projeto (truncado, completo no hover) e **Remover**. Atalhos: **Ctrl+N** nova sessao, **Ctrl+K** foca a busca de sessoes, **Esc** fecha Configuracoes e cancela modais.
- **Area central:** tela inicial sem sessao, com o campo de mensagem no meio; ao abrir uma sessao o campo desliza para baixo e a conversa ocupa uma coluna de largura fixa (560 px). No campo: **Anexar** (clipe cinza) a esquerda e **Enviar** (ou **Parar (Esc)**) a direita; o seletor de **modelo** fica dentro do campo na tela inicial e logo abaixo dele durante a conversa. Os cartoes de aprovacao das ferramentas de tela dizem em portugues o que o agente quer fazer ("O agente quer clicar com o mouse").
- **Anexos:** imagens (png, jpg, gif, webp, ate 5 MB, ate 7 por mensagem) vao como parte `image` do turno. Outros arquivos entram no texto como `[arquivo anexado: caminho]`, porque o host so aceita texto, imagem e skill.
- **Modelo:** a lista vem de `model/list` e a troca usa `session/setModel`.
- **Tema:** claro ou escuro, escolhido em Configuracoes e salvo. Fundos monocromaticos; a unica cor de destaque para acoes e o azul do Muse **#2563EB** (5,17:1 com o branco), sempre com letra branca por cima, igual nos dois temas. Os botoes usam tres variantes do tema central (`primary_button` / `secondary_button` / `ghost_button` em `src/ui/app.rs`): primario azul com letra branca, secundario com fundo do tema e ghost sem moldura, so acendendo no hover — um so primario por tela. Todos tem altura 36 px, raio 8 e respiro lateral 16 (vertical 11). Textos: titulo 20, corpo e botao 14, pequeno 12, monospace 13. Links, selecao e borda de hover/active usam o mesmo azul (#3B82F6 no tema escuro, onde #2563EB nao tem contraste suficiente sobre o preto). O botao de confirmar do modal mantem o proprio preenchimento (vermelho de perigo para "Encerrar host", ambar de aviso para "Observar e agir").
- **Campos de texto:** "Buscar nas sessões", "Programa muse" e "Caminho da pasta" tem 36 px de altura, como os botoes, com margem vertical simetrica de 9 px para o texto ficar centralizado (o `TextEdit` de linha unica do egui alinha o texto no topo por padrao). Na lista de projetos, cada linha mostra so o nome da pasta, com o caminho completo no hover — antes o caminho inteiro ia por baixo do botao Remover.
- **Aviso de Computer Use (so Windows):** quando o agente usa a tela, uma borda azul em degrade acende nas bordas do monitor (fica acesa ate 4 s apos a ultima acao) e, a cada clique, uma seta azul com anel aparece no ponto clicado por **3 s** (com um glide de 0,30 s vindo do clique anterior, quando ha um). No Linux nao ha borda nem ponteiro.
- **Confirmacoes:** "Observar e agir", "Sem perguntas" e "Encerrar host" (com turnos em andamento) abrem um modal; Esc cancela.

## Configuracoes

O botao **Configuracoes** (rodape da barra lateral) abre a janela com: tema, nivel de Computer Use, **MCPs**, aprovacao de ferramentas, programa `muse` (`muse` / `muse.exe` no `PATH` ou caminho absoluto), isolamento em git worktree, lista de projetos e **Encerrar host**. Esc fecha a janela. Tudo e salvo em JSON na pasta de configuracao do sistema (`%APPDATA%\muse-cowork-rs\config.json` no Windows ou `~/.config/muse-cowork-rs/config.json` no Linux).

**MCPs:** a secao mostra o servidor embutido de Computer Use (`muse-cowork-screen`, com o nivel atual) e permite adicionar servidores MCP proprios (nome, comando, argumentos separados por espaco), habilitar/desabilitar e remover cada um. Os habilitados entram no `config.mcpServers` de toda sessao criada ou retomada, junto com o de tela; o nome `muse-cowork-screen` e reservado para o embutido. A barra superior mostra o status: `MCP: N` (1 de tela + proprios habilitados).

Modos de aprovacao: **Perguntar quando nao houver regra** (`ask` -> `promptUnmatched`), **Quando o agente pedir** (`workspace` -> `onRequest`) e **Sem perguntas** (`yolo` -> `allowAll`). Com o Computer Use ligado, o app aprova sozinho as ferramentas do proprio servidor de tela, so ate onde o nivel permite (Observar: captura, `zoom` e `wait`; Observar e agir: todas) e prefere lembrar a escolha; cartao com erro fica para voce.

## Modelo de seguranca e Computer Use (`--level` / `--level-file`)

O servidor MCP embutido (`--mcp-screen`) implementa tres niveis de seguranca (`SafetyLevel`):
1. `off` (**Off**): qualquer `tools/call` retorna `isError: true` ("Computer Use desligado").
2. `observe` (**Observar**, padrao): so `take_screenshot` funciona (redimensionado para no maximo 1280px de largura em JPEG, qualidade 80); ferramentas de input (`mouse_click`, `type_text`, `key_press`) sao recusadas.
3. `act` (**Observar e agir**): habilita captura e input (`mouse_click`, `type_text`, `key_press`). Na UI, mudar para este nivel exige confirmacao explicita em dialogo na primeira vez da sessao — e "Observar e agir" nunca volta sozinho ao abrir o app: o nivel salvo volta como "Observar" a cada execucao (`startup_level`), entao a confirmacao e pedida de novo.

### Computer Use com comportamento humano
O input e feito para o usuario ver o servico acontecendo, nao so o resultado:
- `mouse_click` desliza o cursor de onde ele esta ate o ponto em 12 passos com ease-out (~300 ms), cai exatamente no alvo, espera 80 ms e so entao clica (~380 ms no total). A descricao da ferramenta pede para preferir clicar com o mouse a abrir coisas pelo teclado.
- `type_text` digita letra por letra (30 ms por tecla; 5 ms por tecla em textos com mais de 300 caracteres), ate o limite de 10.000 caracteres. Um texto de 300 caracteres leva ~9 s; um de 10.000, ~50 s.
- A cada clique, o overlay mostra a seta azul no ponto por 3 s (so Windows; veja "A interface").

### Coordenadas e precisao
- `take_screenshot` devolve a imagem JPEG (no maximo 1280 px de largura) e, num segundo bloco de texto, as dimensoes: `"<largura>x<altura> original=<largura>x<altura> scale=<escala>"`. O agente recebe, portanto, as dimensoes originais e a escala.
- `mouse_click` usa coordenadas **no espaco da ultima screenshot**: o servidor remapeia para pixels reais da tela (`map_click_coordinates`). O arredondamento de ida e volta impoe no maximo **1 px real de erro** numa tela 1920x1080 (escala 2/3) e numa 2560x1440 (escala 1/2); o passo minimo enderecavel e de 1,5 px real (1920) e 2 px real (2560). Para botoes e campos comuns isso e desprezivel; para alvos muito pequenos (icone de ~8-12 px, que vira ~4-8 px na screenshot) o erro e a perda de detalhe do JPEG pesam.
- Sem nenhuma screenshot anterior, o clique e recusado ("capture a tela antes de clicar"): sem escala nao ha o que remapear. Clique sempre depois de uma screenshot.
- A captura (`screen`) e o clique cobrem so o monitor primario; `active_window` soma a origem da janela ativa as coordenadas. Se a janela se moveu depois da screenshot, a posicao e reconferida na hora do clique.

### Troca dinamica sem reiniciar (`--level-file`)
Quando uma sessao e iniciada com nivel diferente de `Off`, a UI registra o proprio binario em `session/start.config.mcpServers` com `--mcp-screen --level-file <caminho>`. `tools/list` traz sempre as quatorze ferramentas (e as quatro `test_*` registram um teste de tela passo a passo em `.muse-tests/<data>-<nome>/` com `report.md`, `report.json` e capturas de antes e depois por tentativa; `take_screenshot`, `zoom`, `wait`, `mouse_click` com `double` e `hold_ms` (clicar e segurar), `mouse_move` (passar o mouse), `key_hold` (segurar teclas por um tempo: andar com w a s d ou setas), `mouse_scroll`, `mouse_drag`, `type_text`, `key_press`; as de acao devolvem por padrao uma nova screenshot depois de `settle_ms`, desligavel com `screenshot_after: false`) (o host le a lista uma vez, ao subir o servidor); a cada `tools/call` o servidor relê esse arquivo e confere o nivel — ou seja, mudar o nivel na UI vale para a **proxima** chamada, sem reiniciar o servidor. O `type_text` reconfere o nivel antes de cada tecla, entao uma digitacao longa para na tecla seguinte se o nivel for revogado no meio dela (a resposta diz quantos caracteres sairam). Quando `--level-file` esta presente, ele prevalece sobre `--level` e opera **fail-closed**: se o arquivo estiver ilegivel ou contiver texto invalido, o servidor assume `Off`. Tambem assume `Off` se o arquivo ficar mais de 10 s sem ser tocado (data de modificacao): o app faz essa batida a cada 2 s e, se morrer, a permissao fecha sozinha. Quem usa `--level-file` fora do app precisa tocar o arquivo de tempos em tempos. Cada janela usa o proprio arquivo (`computer_use_level_<pid>.txt`).

### Testes de tela (`test_*`)
As ferramentas `test_start`, `test_step`, `test_result` e `test_finish` (nivel "Observar e agir") registram um teste de tela passo a passo em `.muse-tests/<data>-<nome>/`: `report.md` e `report.json`, regravados a cada passo, mais as capturas de antes e depois de cada tentativa. Repetir um passo que falhou, com a mesma descricao, conta como nova tentativa (ate 10); texto digitado nao entra no relatorio (so o tamanho). `dir` precisa ficar dentro da pasta de trabalho do servidor. Adicione `.muse-tests/` ao `.gitignore` dos projetos testados.

### Limites do Wayland (Linux)
Em sessoes Wayland puras:
- A captura de tela via `xcap` pode exigir o portal XDG (`xdg-desktop-portal`) e permissao interativa do usuario.
- O controle de mouse/teclado via `enigo` normalmente exige `DISPLAY` (X11 ou XWayland).
- Quando o ambiente nao possui display ou permissao, o servidor MCP **nao entra em panico**: retorna `PlatformUnsupported` como `isError: true` e mantem o loop JSON-RPC vivo.

## Metodos MSP (implementados vs. declarados)

### Implementados com camada tipada/fluxo completo na UI e no cliente
- Handshake: `initialize` (validacao de `serverInfo.name == "muse"`, `serverInfo.version`, `schema.version == 1`), notificacao `initialized`
- Sessoes: `session/start` (com fallback automatico sem `approvalMode` em `approval_mode_ceiling` e registro de `config.mcpServers`), `session/list`, `session/read`, `session/resume`, `session/setApprovalMode`
- Modelos: `model/list` (catalogo por sessao, com nova tentativa apos 3 s se falhar) e `session/setModel`
- Turnos: `turn/start` (texto mais imagens, com `workspaceRoots` quando isolado em worktree), `turn/interrupt` (`retract: false`, estado "Parando..." ate notificacao terminal)
- Aprovacoes: `approval/decide` (anti-replay por `(sessionId, approvalId) -> requirementId`, `requirementId` pinado no card, retry unico em `[retryable=true]`, tratamento de `-32051` como terminal, cards compostos ate `terminal=true`), recibo imediato `{}` para requests do servidor `approval/request` e `userInput/request`
- Entrada do usuario e saidas: `userInput/answer`, `item/readOutput` (blocos limitados a 64 KiB, offset <= 64 MiB, `outputRef` <= 2048 chars)
- Notificacoes tratadas no pump + `EventBuffer` (capacidade 2000) + `SerializedPoller`: `turn/started`, `turn/completed`, `turn/stopped`, `turn/retracted`, `turn/retryScheduled`, `turn/unqueued`, `item/started`, `item/delta`, `item/updated`, `item/completed`, `approval/requested`, `approval/updated`, `approval/resolved`, `userInput/requested`

### Sem camada propria (use `MuseHost::request` quando precisar)
- `session/fork`, `session/setReasoningEffort`, `session/rename`, `session/compact`, `session/userShell`, `skill/list`, `approval/listPending`, `view/page`. Eram wrappers sem uso e foram removidos; recoloque cada um quando uma tela precisar dele.

### Apenas declarados / tolerados sem erro
- Notificacoes informativas toleradas sem erro: `session/approvalModeChanged`, `session/branchChanged`, `session/contextUsage`, `session/tokenUsage`, `session/todoListChanged`, `session/goalChanged`, `skill/changed`, `muse/refused`
- Controle de subagentes (`subagent/*`) e `turn/steer` / `turn/unqueue` podem ser enviados diretamente via `MuseHost::request`.

## Testes

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Os testes automaticos cobrem protocolo, worktree, servidor MCP e a logica da UI com dados simulados. Nada disso substitui rodar contra um `muse serve` real: veja o roteiro em [`docs/TESTE-REAL.md`](docs/TESTE-REAL.md).
