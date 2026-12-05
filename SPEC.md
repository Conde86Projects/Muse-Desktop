# SPEC: muse-cowork-rs

## Objective
Cliente desktop nativo em Rust para orquestrar o CLI `muse serve` via JSON-RPC 2.0 (MSP) por stdin/stdout, com servidor MCP de Computer Use embutido no mesmo binario. Sucesso = conectar, criar e retomar sessoes, trocar modelo, enviar turnos com anexos, aprovar ferramentas e capturar tela, com testes automaticos verdes e roteiro manual aprovado.

## Tech Stack
Rust edition 2021, toolchain MSVC estavel no Windows. `eframe`/`egui 0.31` + `tokio 1` (rt multi-thread, process, sync, time), `serde 1` + `serde_json 1`, `uuid 1`, `xcap 0.3`, `enigo 0.3`, `rfd 0.15`, `dirs 6`, `image 0.25`, `thiserror 2`, `base64 0.22`.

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
docs/TESTE-REAL.md           -> roteiro manual de 16 passos na UI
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

## Testing Strategy
- Unitarios em `src/` com cliente falso (`make_test_client`, `build_connected_test_host`, `next_frame`): handshake, `session/start` com fallback de `approval_mode_ceiling`, `setApprovalMode` envia `mode`, anti-replay de aprovacoes, limites de anexo/saida, `EventBuffer` + `SerializedPoller`.
- Integracao `tests/mcp_stdio.rs`: `initialize`, `tools/list`, bloqueio de input em `observe`.
- Real ignorado `tests/real_host.rs`: handshake, `session/list`, `session/start`, `model/list`, `session/setApprovalMode`; nao envia turno para nao gastar cota.
- Manual `docs/TESTE-REAL.md`: 16 passos (conectar, criar sessao, trocar modelo, texto, imagem pequena/grande, documento, aprovacao, Esc, modo de aprovacao, `observe`/`act`, tema, encerrar host, banner com host parado).

## Boundaries
- Always: rodar `cargo test` antes de commit; validar entradas (`require_non_empty`, limites de 5 MB / 7 imagens / 64 KiB por bloco); fail-closed no `--level-file` (arquivo ilegivel = `Off`); nunca apagar worktree com alteracoes nao salvas.
- Ask first: adicionar wrapper MSP novo (o README removeu os sem uso; repor so quando uma tela precisar); mudar nome de campo de protocolo; mudar niveis de seguranca ou comportamento de aprovacao.
- Never: commitar segredos ou `config.json` com caminhos locais; apagar pasta/branch de sessao com trabalho nao salvo; remover ou pular teste que falha sem aprovacao.

## Success Criteria
- [ ] `cargo test` passa (55 testes lib + `mcp_stdio`), `real_host` passa com `muse` real no PATH.
- [ ] Os 16 passos de `docs/TESTE-REAL.md` passam no Windows; captura/input degradam sem panico no Wayland sem display.
- [ ] Trocar modo em Configuracoes atualiza a sessao ativa via `session/setApprovalMode` e vale para novas sessoes; se o host recusar, a seleção volta ao modo anterior com mensagem clara.
- [ ] `cargo clippy --all-targets -- -D warnings` sem avisos.

## Open Questions
- Nenhuma no momento. `approval_mode_ceiling` em `session/setApprovalMode`: a troca mostra "o host não permite esse modo" e a seleção volta ao modo anterior (`reverted_approval_mode`); `session/start` mantem o retry silencioso sem `approvalMode`. Falta observar contra host real com teto.
