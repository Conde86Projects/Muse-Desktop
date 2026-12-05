# `muse-cowork-rs`

Cliente desktop nativo em Rust (`eframe`/`egui` + `tokio`) para orquestrar o CLI `muse serve` (Meta Muse Code) via JSON-RPC 2.0 (MSP) por stdin/stdout, com servidor MCP de **Computer Use** (tela + mouse/teclado) embutido no mesmo binario (`--mcp-screen`).

## Como compilar e rodar

### Windows
Requisitos:
- Rust (toolchain MSVC estavel)
- `git` no `PATH` (para isolamento opcional em `git worktree`; o botao "Remover worktree da sessao" apaga a pasta e o branch, e o git recusa se houver alteracoes nao salvas)
- `muse.exe` no `PATH` ou caminho informado diretamente na barra lateral da UI

```powershell
cargo build
cargo build --release
cargo run
```

Para executar o servidor MCP de Computer Use diretamente por stdio:
```powershell
cargo run -- --mcp-screen --level observe
```

> **Nota Windows (`windows_subsystem`)**: propositalmente **nao** usamos `#![windows_subsystem = "windows"]` em release para que o modo `--mcp-screen` mantenha `stdin`/`stdout` funcionais quando invocado por `muse serve` como processo filho stdio.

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

## Apontando o binario `muse`

Na barra lateral esquerda, no campo **Binario muse**, informe `muse` / `muse.exe` (caso esteja no `PATH`) ou o caminho absoluto do executavel. O valor e salvo automaticamente em JSON na pasta de configuracao do sistema operacional (`%APPDATA%\muse-cowork-rs\config.json` no Windows ou `~/.config/muse-cowork-rs/config.json` no Linux), junto com a lista de projetos e o nivel de Computer Use.

## Modelo de seguranca e Computer Use (`--level` / `--level-file`)

O servidor MCP embutido (`--mcp-screen`) implementa tres niveis de seguranca (`SafetyLevel`):
1. `off` (**Off**): `tools/list` retorna lista vazia e qualquer `tools/call` retorna `isError: true` ("Computer Use desligado").
2. `observe` (**Observar**, padrao): expoe apenas `take_screenshot` (redimensionado para no maximo 1280px de largura em JPEG); ferramentas de input (`mouse_click`, `type_text`, `key_press`) sao recusadas.
3. `act` (**Observar e agir**): habilita captura e input (`mouse_click`, `type_text`, `key_press`). Na UI, mudar para este nivel exige confirmacao explicita em dialogo na primeira vez da sessao.

### Troca dinamica sem reiniciar (`--level-file`)
Quando uma sessao e iniciada com nivel diferente de `Off`, a UI registra o proprio binario em `session/start.config.mcpServers` com `--mcp-screen --level-file <caminho>`. A cada chamada `tools/list` e `tools/call`, o servidor relê esse arquivo. Quando `--level-file` esta presente, ele prevalece sobre `--level` e opera **fail-closed**: se o arquivo estiver ilegivel ou contiver texto invalido, o servidor assume `Off`.

### Limites do Wayland (Linux)
Em sessoes Wayland puras:
- A captura de tela via `xcap` pode exigir o portal XDG (`xdg-desktop-portal`) e permissao interativa do usuario.
- O controle de mouse/teclado via `enigo` normalmente exige `DISPLAY` (X11 ou XWayland).
- Quando o ambiente nao possui display ou permissao, o servidor MCP **nao entra em panico**: retorna `PlatformUnsupported` como `isError: true` e mantem o loop JSON-RPC vivo.

## Metodos MSP (implementados vs. declarados)

### Implementados com camada tipada/fluxo completo na UI e no cliente
- Handshake: `initialize` (validacao de `serverInfo.name == "muse"`, `serverInfo.version`, `schema.version == 1`), notificacao `initialized`
- Sessoes: `session/start` (com fallback automatico sem `approvalMode` em `approval_mode_ceiling` e registro de `config.mcpServers`), `session/list`, `session/read`, `session/resume`, `session/setApprovalMode`
- Turnos: `turn/start` (com `workspaceRoots` quando isolado em worktree), `turn/interrupt` (`retract: false`, estado "Parando..." ate notificacao terminal)
- Aprovacoes: `approval/decide` (anti-replay por `(sessionId, approvalId) -> requirementId`, `requirementId` pinado no card, retry unico em `[retryable=true]`, tratamento de `-32051` como terminal, cards compostos ate `terminal=true`), recibo imediato `{}` para requests do servidor `approval/request` e `userInput/request`
- Entrada do usuario e saidas: `userInput/answer`, `item/readOutput` (blocos limitados a 64 KiB, offset <= 64 MiB, `outputRef` <= 2048 chars)
- Notificacoes tratadas no pump + `EventBuffer` (capacidade 2000) + `SerializedPoller`: `turn/started`, `turn/completed`, `turn/stopped`, `turn/retracted`, `turn/retryScheduled`, `turn/unqueued`, `item/started`, `item/delta`, `item/updated`, `item/completed`, `approval/requested`, `approval/updated`, `approval/resolved`, `userInput/requested`

### Sem camada propria (use `MuseHost::request` quando precisar)
- `session/fork`, `session/setModel`, `session/setReasoningEffort`, `session/rename`, `session/compact`, `session/userShell`, `model/list`, `skill/list`, `approval/listPending`, `view/page`. Eram wrappers sem uso e foram removidos; recoloque cada um quando uma tela precisar dele.

### Apenas declarados / tolerados sem erro
- Notificacoes informativas toleradas sem erro: `session/approvalModeChanged`, `session/branchChanged`, `session/contextUsage`, `session/tokenUsage`, `session/todoListChanged`, `session/goalChanged`, `skill/changed`, `muse/refused`
- Controle de subagentes (`subagent/*`) e `turn/steer` / `turn/unqueue` podem ser enviados diretamente via `MuseHost::request`.

## Testes

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```
