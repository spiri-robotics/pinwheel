//! A role's MCP setting is a maximum for every connection of its members, whatever their token
//! grants and whichever MCP URL they use, and an MCP token reaches nothing but MCP.
#![cfg(feature = "mcp")]

use serde_json::{json, Value};
use sqlx::{Pool, Postgres};
use windmill_test_utils::*;

async fn mcp(port: u16, path: &str, token: &str, method: &str, params: Value) -> Value {
    let body = reqwest::Client::new()
        .post(format!("http://localhost:{port}{path}"))
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let data = body
        .lines()
        .find_map(|l| l.strip_prefix("data: "))
        .unwrap_or(&body);
    serde_json::from_str(data).unwrap_or(Value::Null)
}



const DEFAULT: &str = "/api/mcp";

async fn token(db: &Pool<Postgres>, name: &str, email: &str, scopes: &[&str], bound: bool) {
    sqlx::query(
        "INSERT INTO token (token_hash, token_prefix, email, label, super_admin, scopes, workspace_id)
         VALUES (encode(sha256($1::text::bytea), 'hex'), left($1::text, 10), $2, 'mcp', false, $3, $4)",
    )
    .bind(name)
    .bind(email)
    .bind(scopes.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    .bind(bound.then_some("test-workspace"))
    .execute(db)
    .await
    .unwrap();
}


#[sqlx::test(fixtures("base"))]
async fn mcp_tokens_reach_mcp_alone(db: Pool<Postgres>) -> anyhow::Result<()> {
    initialize_tracing().await;
    token(
        &db,
        "MCPONLY_TOKEN",
        "test@windmill.dev",
        &["mcp:all", "mcp:session"],
        true,
    )
    .await;
    let server = ApiServer::start_mcp(db.clone()).await?;
    let port = server.addr.port();
    let list = mcp(port, DEFAULT, "MCPONLY_TOKEN", "tools/list", json!({})).await;
    assert!(list["result"]["tools"].is_array(), "{list}");

    let client = reqwest::Client::new();
    for route in [
        "w/test-workspace/scripts/list",
        "w/test-workspace/jobs/list",
        "w/test-workspace/variables/list",
    ] {
        let status = client
            .get(format!("http://localhost:{port}/api/{route}"))
            .bearer_auth("MCPONLY_TOKEN")
            .send()
            .await?
            .status();
        assert_eq!(status, 403, "{route}");
    }

    for (scopes, ok) in [
        (vec!["mcp:all", "scripts:read"], false),
        (vec!["mcp:all", "if_jobs:filter_tags:deno"], true),
    ] {
        let status = client
            .post(format!("http://localhost:{port}/api/users/tokens/create"))
            .bearer_auth("SECRET_TOKEN")
            .json(&json!({"label": "mixed", "scopes": scopes}))
            .send()
            .await?
            .status();
        assert_eq!(status.is_success(), ok, "{scopes:?}: {status}");
    }
    Ok(())
}

