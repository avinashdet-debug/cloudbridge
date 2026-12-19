use crate::cache::ChunkCache;
use anyhow::Result;
use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use std::net::SocketAddr;

#[derive(Clone)]
struct LanState {
    cache: ChunkCache,
}

pub async fn serve_lan(cache: ChunkCache, bind_addr: &str) -> Result<()> {
    cache.ensure_dirs()?;
    let state = LanState { cache };

    let app = Router::new()
        .route("/health", get(health))
        .route("/manifests", get(list_manifests))
        .route("/manifests/{name}", get(get_manifest))
        .route("/chunks/{hash}", get(get_chunk))
        .with_state(state);

    let addr: SocketAddr = bind_addr.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;

    println!("CloudBridge LAN/Wi-Fi chunk server running on http://{}", addr);
    if addr.ip().is_unspecified() {
        if let Ok(local_ip) = local_ip_address::local_ip() {
            println!(
                "Share this peer URL on your local Wi-Fi: http://{}:{}",
                local_ip,
                addr.port()
            );
        }
    }
    println!("Press Ctrl+C to stop.");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn health(State(state): State<LanState>) -> Json<serde_json::Value> {
    let stats = state.cache.stats().ok();
    Json(serde_json::json!({
        "ok": true,
        "service": "cloudbridge-lan",
        "cache": stats,
    }))
}

async fn list_manifests(State(state): State<LanState>) -> Response {
    match state.cache.list_manifests() {
        Ok(items) => Json(serde_json::json!({ "manifests": items })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn get_manifest(
    State(state): State<LanState>,
    Path(name): Path<String>,
) -> Response {
    // Reject path traversal attempts and non-JSON files.
    if name.is_empty()
        || !name.ends_with(".json")
        || name.contains("..")
        || name.contains('/')
        || name.contains('\\')
    {
        return (StatusCode::BAD_REQUEST, "invalid manifest name").into_response();
    }
    let path = state.cache.manifests_root().join(&name);
    match std::fs::read_to_string(&path) {
        Ok(body) => (
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            body,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "manifest not found").into_response(),
    }
}

async fn get_chunk(
    State(state): State<LanState>,
    Path(hash): Path<String>,
) -> Response {
    let valid_hash = hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit());
    if !valid_hash {
        return (StatusCode::BAD_REQUEST, "invalid sha256 chunk hash").into_response();
    }
    match state.cache.read_chunk(&hash) {
        Ok(bytes) => (
            [(header::CONTENT_TYPE, "application/octet-stream")],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "chunk not found").into_response(),
    }
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
