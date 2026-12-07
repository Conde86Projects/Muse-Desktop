use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn send_and_read(
    stdin: &mut std::process::ChildStdin,
    reader: &mut BufReader<std::process::ChildStdout>,
    frame: Value,
) -> Value {
    writeln!(stdin, "{frame}").expect("escrever no stdin");
    stdin.flush().expect("flush stdin");
    let mut line = String::new();
    reader.read_line(&mut line).expect("ler linha do stdout");
    serde_json::from_str(&line).expect("resposta deve ser JSON valido")
}

#[test]
fn mcp_stdio_initialize_tools_list_and_blocks_input_in_observe() {
    let bin = env!("CARGO_BIN_EXE_muse-cowork-rs");
    let mut child = Command::new(bin)
        .args(["--mcp-screen", "--level", "observe"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("falha ao iniciar binario muse-cowork-rs --mcp-screen");

    let mut stdin = child.stdin.take().expect("stdin piped");
    let stdout = child.stdout.take().expect("stdout piped");
    let mut reader = BufReader::new(stdout);

    // 1. initialize
    let init = send_and_read(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "clientInfo": {"name": "integration-test", "version": "0.1.0"}
            }
        }),
    );
    assert_eq!(init["jsonrpc"], "2.0");
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(init["result"]["serverInfo"]["name"], "muse-cowork-screen");

    // 2. notifications/initialized (nao devolve resposta)
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
    )
    .expect("enviar notificacao initialized");
    stdin.flush().expect("flush");

    // 3. tools/list traz as 12 ferramentas em qualquer nivel (quem barra e o tools/call)
    let list = send_and_read(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }),
    );
    let tools = list["result"]["tools"]
        .as_array()
        .expect("tools deve ser array");
    assert_eq!(tools.len(), 12);
    assert_eq!(tools[0]["name"], "take_screenshot");

    // 4. tools/call de input bloqueada em observe (nao tira screenshot real)
    let call = send_and_read(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "mouse_click",
                "arguments": {"x": 100, "y": 100, "button": "left"}
            }
        }),
    );
    assert_eq!(call["id"], 3);
    assert_eq!(call["result"]["isError"], true);

    drop(stdin);
    let status = child.wait().expect("aguardar encerramento do processo");
    assert!(status.success(), "servidor MCP deve encerrar limpo em EOF");
}
