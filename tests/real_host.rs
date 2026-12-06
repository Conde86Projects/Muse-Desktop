//! Teste contra um `muse serve` de verdade. Fica `#[ignore]`: so roda quando pedido.
//!
//! ```powershell
//! $env:MUSE_BIN = "muse"   # opcional; o app acha muse.exe/.cmd/.bat no PATH do Windows
//! cargo test --test real_host -- --ignored --nocapture
//! ```
//!
//! Cobre handshake, `session/list`, `model/list`, `session/start` e `session/setApprovalMode`. Nao envia turno: isso
//! gastaria cota do modelo.
//!
//! Cada execucao deixa uma sessao `muse-real-*` na lista do Muse: o protocolo nao tem como apagar
//! sessao, entao apague a mais na mao quando enjoar delas.

use std::time::Duration;

use muse_cowork_rs::protocol::muse_rpc::{MuseHost, SandboxMode};
use serde_json::json;

fn muse_bin() -> String {
    std::env::var("MUSE_BIN").unwrap_or_else(|_| "muse".to_string())
}

#[tokio::test]
#[ignore = "precisa de um muse real instalado"]
async fn real_host_handshake_models_and_session() {
    let workspace = std::env::temp_dir().join(format!("muse-real-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&workspace).unwrap();

    let host = MuseHost::spawn(&muse_bin(), &workspace, SandboxMode::Workspace)
        .await
        .expect("spawn + handshake com o muse real");
    println!(
        "host: {} {} (schema {})",
        host.info.server_name, host.info.server_version, host.info.schema_version
    );
    assert_eq!(host.info.server_name, "muse");
    assert!(host.is_alive());

    let (sessions, _) = host.list_sessions(None).await.expect("session/list");
    println!("sessoes existentes: {}", sessions.len());

    let session = host
        .start_session(workspace.to_str().unwrap(), Some("ask"), None)
        .await
        .expect("session/start");
    println!("sessao criada: {} ({})", session.session_id, session.title);
    assert!(!session.session_id.is_empty());

    let models = host
        .request("model/list", json!({ "sessionId": session.session_id }))
        .await
        .expect("model/list");
    println!("model/list: {models}");
    assert!(
        models.get("models").is_some(),
        "resposta sem `models`: {models}"
    );

    for mode in ["ask", "workspace", "yolo"] {
        host.set_approval_mode(&session.session_id, mode)
            .await
            .unwrap_or_else(|e| panic!("session/setApprovalMode {mode}: {e}"));
    }

    host.stop(Duration::from_secs(3)).await;
    assert!(!host.is_alive());
    let _ = std::fs::remove_dir_all(&workspace);
}
