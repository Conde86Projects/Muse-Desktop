# Roteiro de teste contra um `muse` real

Os testes automaticos usam dados simulados. Este roteiro cobre o que so um `muse serve` de verdade mostra.

## 1. Teste automatico (sem gastar cota)

```powershell
cargo test --test real_host -- --ignored --nocapture
```

Usa o `muse` do `PATH` (no Windows o app acha `muse.exe`, `muse.cmd` ou `muse.bat`). Para outro programa: `$env:MUSE_BIN = "C:\caminho\muse.cmd"`.

Cobre: handshake (`schema 1`), `session/list`, `session/start`, `model/list` e `session/setApprovalMode` (`ask`, `workspace`, `yolo`). Nao envia turno.
A primeira partida pode levar cerca de 25 s (o launcher e um script PowerShell).

## 2. Roteiro manual na interface (`cargo run`)

Marque cada item. Anote o que falhar com a mensagem exibida.

| # | Passo | Esperado |
|---|-------|----------|
| 1 | **Conectar** | Estado do host muda para conectado; sessoes antigas aparecem |
| 2 | **+ Nova sessao** | Sessao criada e aberta; campo de mensagem ativo |
| 3 | Abrir o seletor de modelo | Lista vinda de `model/list`, modelo ativo marcado |
| 4 | Trocar de modelo | Chip mostra o novo modelo (`session/setModel`) |
| 5 | Enviar texto curto | Resposta em streaming; botao vira **Parar (Esc)** |
| 6 | Anexar uma imagem pequena e enviar | Chip da imagem; o modelo descreve a imagem |
| 7 | Anexar imagem > 5 MB | Aviso claro, nada e enviado |
| 8 | Anexar documento | Caminho vai no texto como `[arquivo anexado: ...]` |
| 9 | Pedir uma acao que exige aprovacao | Card de aprovacao; Aprovar e Negar funcionam |
| 10 | Esc durante um turno | "Parando..." e depois turno encerrado |
| 11 | Configuracoes: modo de aprovacao | Sessao ativa troca na hora (`session/setApprovalMode`); novas sessoes usam o modo escolhido |
| 12 | Computer Use em **Observar** | Captura de tela funciona; clique/digitacao recusados |
| 13 | Computer Use em **Observar e agir** | Modal de confirmacao; depois input funciona |
| 14 | Tema escuro | Contraste legivel em conversa, modais e Configuracoes |
| 15 | **Encerrar host** com turno ativo | Modal de confirmacao; Esc cancela |
| 16 | Mensagem com host parado | Banner com causa e proximo passo |

## 3. Ubuntu

```bash
cargo build --release
MUSE_BIN=muse cargo test --test real_host -- --ignored --nocapture
```

Em Wayland puro, a captura pode pedir o portal XDG e o input exige XWayland (veja o README).
