# SPEC: muse-cowork-rs

## Objective
Cliente desktop nativo em Rust para orquestrar o CLI `muse serve` via JSON-RPC 2.0 (MSP) por stdin/stdout, com servidor MCP de Computer Use embutido no mesmo binario. Sucesso = conectar, criar e retomar sessoes, trocar modelo, enviar turnos com anexos, aprovar ferramentas e capturar tela, com testes automaticos verdes e roteiro manual aprovado.

## Tech Stack
Rust edition 2021, toolchain MSVC estavel no Windows. `eframe`/`egui 0.31` + `tokio 1` (rt multi-thread, process, sync, time), `serde 1` + `serde_json 1`, `uuid 1`, `xcap 0.3`, `enigo 0.3`, `rfd 0.15`, `dirs 6`, `image 0.25`, `base64 0.22`.

## Commands
```powershell
cargo build
cargo build --release
cargo run
cargo run -- --mcp-screen --level observe
cargo test
cargo clippy --all-targets -- -D warnings
cargo test --test real_host -- --ignored --nocapture
```

## Project Structure
```text
src/main.rs                  -> entrada; modo `--mcp-screen` por stdio
src/lib.rs                   -> biblioteca (`mcp`, `protocol`, `ui`)
src/protocol/muse_rpc.rs     -> cliente MSP, sessoes, turnos, aprovacoes, modelos
src/protocol/worktree.rs     -> isolamento em git worktree
src/mcp/screen_server.rs      -> servidor MCP de tela/mouse/teclado (`off`/`observe`/`act`)
src/ui/app.rs                -> UI eframe/egui, sessoes, anexos, aprovacoes
tests/mcp_stdio.rs           -> MCP via stdio com dados simulados
tests/real_host.rs           -> contra `muse` real (ignorado por padrao, sem gastar cota)
docs/TESTE-REAL.md           -> roteiro manual de 20 passos na UI
```

## Code Style
Funcoes que falam com o host retornam `Result<_, String>` com mensagem em portugues e validam entrada com `require_non_empty`:
```rust
pub async fn set_approval_mode(&self, session_id: &str, ui_mode: &str) -> Result<Value, String> {
    let session_id = require_non_empty(session_id, "sessionId")?;
    let mode = host_approval_mode(ui_mode)
        .ok_or_else(|| format!("modo de aprovacao invalido: {ui_mode}"))?;
```
Mapeamento UI -> host: `ask` -> `promptUnmatched`, `workspace` -> `onRequest`, `yolo` -> `allowAll`.

## Tema e Computer Use (comportamento atual)

- Tema central unico em `src/ui/theme.rs` (`apply_theme`); estado puro do chat em `src/ui/chat.rs` (reducer + anexos + rascunhos + reconexao, sem `egui`); `src/ui/app.rs` fica com a janela, a rede e a renderizacao. Fundos monocromaticos claro/escuro; destaque de acao e o azul do Muse `#3B82F6`, o mesmo nos dois temas e sempre com letra branca (`accent_blue()` / `on_accent()`). Variantes de botao `primary_button()` (azul, letra branca), `secondary_button()` (fundo do tema) e `ghost_button()` (sem moldura, azul, so acende no hover); altura 36, raio 8, `button_padding` (16, 11); textos 20/14/14/12/13 (titulo/corpo/botao/pequeno/monospace); raio de janela 8; `indent` 16. Links, selecao e hover/active usam o azul. O confirmar do modal mantem preenchimento proprio: vermelho de perigo ("Encerrar host") ou ambar de aviso ("Observar e agir").
- Campos "Buscar nas sessões", "Programa muse" e "Caminho da pasta": 36 px de altura com margem vertical simetrica de 9 px (o `TextEdit` de linha unica do egui alinha o texto no topo sem ela). Linha de projeto mostra so o nome da pasta, com o caminho completo no hover.
- Computer Use humano (`src/mcp/screen_server.rs`): `mouse_click` desliza em 12 passos com ease-out (~300 ms), cai exato no alvo, espera 80 ms e clica; `type_text` digita letra por letra (30 ms/tecla, 5 ms/tecla acima de 300 caracteres, maximo 10.000 caracteres); a descricao de `mouse_click` pede para preferir o mouse ao teclado. O ponteiro azul do clique fica 3 s na tela (`TOTAL_S`, `src/ui/overlay.rs`, so Windows), com glide de 0,30 s e anel de 0,9 s; a borda azul fica acesa ate 4 s apos a ultima acao (`AGENT_ACTIVE_WINDOW_MS`).
- Coordenadas: `take_screenshot` devolve JPEG de ate 1280 px de largura (qualidade 80) e o texto `"WxH original=WxH scale=S"` com as dimensoes originais; `mouse_click` recebe coordenadas no espaco da ultima screenshot e remapeia para pixels reais, com erro maximo de 1 px real em 1920x1080 e 2560x1440. Sem screenshot anterior, o clique e recusado. Na janela ativa, a posicao e reconferida na hora do clique. Captura e clique cobrem so o monitor primario.
- Niveis e fail-closed: `off`/`observe`/`act`; `--level-file` vence `--level` e e relido a cada `tools/call` (a troca vale para a proxima chamada) e antes de cada tecla de `type_text` (revogar no meio para a digitacao na tecla seguinte, com contagem do progresso). Arquivo ilegivel, invalido ou sem batida ha mais de 10 s = `Off`; o app bate no arquivo a cada 2 s. "Observar e agir" nunca volta sozinho ao abrir o app (`safe_start_level` rebaixa para "Observar") e exige confirmacao em dialogo na primeira vez da sessao.
- Console no Windows (`src/main.rs`): binario console-subsystem de proposito (stdin/stdout do `--mcp-screen`); GUI e `--mcp-screen` escondem a janela preta so quando o stdin nao vem de um terminal (rodando a mao com `cargo run`, o console do usuario fica). A janela pode piscar um instante antes do hide.

## Testing Strategy
- Unitarios em `src/` com cliente falso (`make_test_client`, `build_connected_test_host`, `next_frame`): handshake, `session/start` com fallback de `approval_mode_ceiling`, `setApprovalMode` envia `mode`, anti-replay de aprovacoes, limites de anexo/saida, `EventBuffer` + `SerializedPoller`.
- Integracao `tests/mcp_stdio.rs`: `initialize`, `tools/list`, bloqueio de input em `observe`.
- Real ignorado `tests/real_host.rs`: handshake, `session/list`, `session/start`, `model/list`, `session/setApprovalMode`; nao envia turno para nao gastar cota.
- Manual `docs/TESTE-REAL.md`: 20 passos (conectar, criar sessao, trocar modelo, texto, imagem pequena/grande, documento, aprovacao, Esc, modo de aprovacao, `observe`/`act` com comportamento humano, tema, encerrar host, banner com host parado, console escondido no Windows, "Observar e agir" nao volta sozinho apos reiniciar, projetos na sidebar, MCPs em Configuracoes).

## Boundaries
- Always: rodar `cargo test` antes de commit; validar entradas (`require_non_empty`, limites de 5 MB / 7 imagens / 64 KiB por bloco); fail-closed no `--level-file` (arquivo ilegivel = `Off`); nunca apagar worktree com alteracoes nao salvas.
- Ask first: adicionar wrapper MSP novo (o README removeu os sem uso; repor so quando uma tela precisar); mudar nome de campo de protocolo; mudar niveis de seguranca ou comportamento de aprovacao.
- Never: commitar segredos ou `config.json` com caminhos locais; apagar pasta/branch de sessao com trabalho nao salvo; remover ou pular teste que falha sem aprovacao.

## Success Criteria
- [ ] `cargo test` passa (testes da lib + `mcp_stdio`), `real_host` passa com `muse` real no PATH.
- [ ] Os 20 passos de `docs/TESTE-REAL.md` passam no Windows; captura/input degradam sem panico no Wayland sem display.
- [ ] Trocar modo em Configuracoes atualiza a sessao ativa via `session/setApprovalMode` e vale para novas sessoes; se o host recusar, a seleção volta ao modo anterior com mensagem clara.
- [ ] `cargo clippy --all-targets -- -D warnings` sem avisos.

## Open Questions
- Nenhuma no momento. `approval_mode_ceiling` em `session/setApprovalMode`: a troca mostra "o host não permite esse modo" e a seleção volta ao modo anterior (`reverted_approval_mode`); `session/start` mantem o retry silencioso sem `approvalMode`. Falta observar contra host real com teto.

## Limitacoes conhecidas (computer-use; ver no Windows antes de fechar)
- Precisao com escala de DPI > 100% no Windows nao foi verificada: a captura (`xcap`) e o `enigo` (que normaliza o `move_mouse` absoluto por `GetSystemMetrics(SM_CXSCREEN/SM_CYSCREEN)` do monitor primario) podem discordar sobre pixels fisicos vs. logicos, e o repo nunca chama `enigo::set_dpi_awareness`. Testar com escala 125%/150% antes de confiar no clique.
- O clique cobre so o monitor primario (`xcap` captura o primario; `enigo` absoluto nao usa `MOUSEEVENTF_VIRTUALDESK`).
- O hide do console no Windows esconde a janela do console associado ao processo quando o stdin nao e um terminal; no `--mcp-screen` por pipe, se o host lancar o filho com o console herdado, o console escondido pode ser o do host. Sob Windows Terminal/ConPTY, `GetConsoleWindow` devolve uma janela falsa e o hide pode nao ter efeito.
- `mouse_click` e `key_press` sao atomicos (12 passos/~380 ms e um clique de tecla): revogar o nivel no meio deles nao interrompe a acao atual, so as proximas. So o `type_text` para no meio (na tecla seguinte).
