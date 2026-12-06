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

> **Nota Windows (`windows_subsystem`)**: usamos `#![windows_subsystem = "windows"]`, entao nem o app nem o servidor MCP filho abrem aquela janela preta de console. O stdio por pipe continua funcionando (subsystem so controla a criacao do console, nao os handles herdados); rodando `--mcp-screen` a mao num terminal, o processo se anexa ao console do pai para mostrar erros.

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

## A interface

- **Barra lateral:** marca, seletor de projeto, busca, botao **+ Nova sessao** e a lista de sessoes agrupada por projeto (clicar no projeto o escolhe; **Abrir...** ao lado do seletor de projeto abre o seletor de pastas do sistema). O app conecta sozinho ao abrir (e tenta de novo se o host cair); em Configuracoes da para apontar o `muse` e testar. No rodape ficam **Configuracoes** e o estado do host.
- **Area central:** tela inicial sem sessao; com sessao, a conversa numa coluna de largura fixa (560 px) e o campo de mensagem arredondado. No campo: **Anexar** a esquerda; **modelo** e **Enviar** (ou **Parar (Esc)**) a direita.
- **Anexos:** imagens (png, jpg, gif, webp, ate 5 MB, ate 7 por mensagem) vao como parte `image` do turno e podem ser enviadas sem texto junto. Outros arquivos entram no texto como `[arquivo anexado: caminho]`, porque o host so aceita texto, imagem e skill (ate 7 documentos por mensagem).
- **Modelo:** a lista vem de `model/list` e a troca usa `session/setModel`.
- **Tema:** claro ou escuro, escolhido em Configuracoes e salvo.
- **Confirmacoes:** "Observar e agir" e "Encerrar host" (com turnos em andamento) abrem um modal; Esc cancela.
- **Sinal de uso da tela:** borda azul nas bordas do monitor e ponteiro onde o agente clicou — so no Windows; no Linux o Computer Use funciona sem esse aviso visual.
- **MCP e Skills:** botao no rodape da barra lateral abre o painel so de leitura — o servidor `muse-cowork-screen` (nivel atual) e as skills do host na sessao ativa, com busca (o host nao tem como listar servidores MCP, entao so o nosso aparece).
- **Sessões:** botão direito numa sessão abre o menu — **Duplicar sessão** (copia no host via `session/fork`), **Remover da lista** (só oculta aqui e salva, pois o host não tem como apagar sessão) e **Copiar ID**.

## Configuracoes

O botao **Configuracoes** (rodape da barra lateral) abre a janela com: tema, nivel de Computer Use, aprovacao de ferramentas, programa `muse` (`muse` / `muse.exe` no `PATH` ou caminho absoluto), isolamento em git worktree, lista de projetos e **Encerrar host**. Esc fecha a janela. Tudo e salvo em JSON na pasta de configuracao do sistema (`%APPDATA%\muse-cowork-rs\config.json` no Windows ou `~/.config/muse-cowork-rs/config.json` no Linux).

Modos de aprovacao: **Perguntar quando nao houver regra** (`ask` -> `promptUnmatched`), **Quando o agente pedir** (`workspace` -> `onRequest`) e **Sem perguntas** (`yolo` -> `allowAll`).

## Modelo de seguranca e Computer Use (`--level` / `--level-file`)

O servidor MCP embutido (`--mcp-screen`) implementa tres niveis de seguranca (`SafetyLevel`):
1. `off` (**Off**): qualquer `tools/call` retorna `isError: true` ("Computer Use desligado").
2. `observe` (**Observar**, padrao): so `take_screenshot` funciona (redimensionado para no maximo 1280px de largura em JPEG); ferramentas de input (`mouse_click`, `type_text`, `key_press`) sao recusadas.
3. `act` (**Observar e agir**): habilita captura e input (`mouse_click`, `type_text`, `key_press`). Na UI, mudar para este nivel exige confirmacao explicita em dialogo na primeira vez; depois fica salvo e volta igual ao reabrir o app (a borda azul avisa quando esta ativo).

### Troca dinamica sem reiniciar (`--level-file`)
Quando uma sessao e iniciada com nivel diferente de `Off`, a UI registra o proprio binario em `session/start.config.mcpServers` com `--mcp-screen --level-file <caminho>`. `tools/list` traz sempre as quatro ferramentas (o host le a lista uma vez, ao subir o servidor); a cada `tools/call` o servidor relê esse arquivo e confere o nivel. Quando `--level-file` esta presente, ele prevalece sobre `--level` e opera **fail-closed**: se o arquivo estiver ilegivel ou contiver texto invalido, o servidor assume `Off`. Tambem assume `Off` se o arquivo ficar mais de 10 s sem ser tocado (data de modificacao): o app faz essa batida a cada 2 s e, se morrer, a permissao fecha sozinha. Quem usa `--level-file` fora do app precisa tocar o arquivo de tempos em tempos. Cada janela usa o proprio arquivo (`computer_use_level_<pid>.txt`).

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
