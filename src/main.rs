//! amoore-ai-rust — точка входа. Принимает вебхук Telegram:
//! POST /webhook (проверка X-Telegram-Bot-Api-Secret-Token), GET /health, GET /.
mod ai_logic;
mod config;
mod db_bridge;
mod http_api;
mod persona;
mod tg_api;
mod tg_handlers;

use std::sync::Arc;

use anyhow::Result;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use crate::ai_logic::AiLogic;
use crate::config::Config;
use crate::db_bridge::DbBridge;
use crate::tg_api::{Tg, Update};
use crate::tg_handlers::{handle_update, AppState};

/// Сравнение секрета за постоянное время (длина секрета не секретна).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn webhook(State(st): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> (StatusCode, &'static str) {
    let got = headers
        .get("x-telegram-bot-api-secret-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !ct_eq(got.as_bytes(), st.cfg.webhook_secret.as_bytes()) {
        return (StatusCode::FORBIDDEN, "forbidden");
    }
    match serde_json::from_slice::<Update>(&body) {
        // Telegram ждёт быстрый ответ: обработку уводим в фон и сразу отвечаем 200
        Ok(update) => {
            tokio::spawn(handle_update(st.clone(), update));
        }
        Err(e) => tracing::warn!("не удалось разобрать апдейт: {e}"),
    }
    (StatusCode::OK, "ok")
}

async fn health(State(st): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok", "supabase": st.db.enabled(), "ai_keys": st.ai.has_keys() }))
}

async fn root() -> &'static str {
    "amoore bot (rust) is running"
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("получен сигнал остановки");
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let cfg = Config::from_env()?;
    let tg = Tg::new(&cfg.bot_token);
    let db = Arc::new(DbBridge::new(cfg.supabase_url.clone(), cfg.supabase_key.clone()));
    let ai = AiLogic::new(cfg.groq_keys.clone(), cfg.openrouter_keys.clone(), cfg.gemini_keys.clone(), cfg.openrouter_model.clone(), cfg.gemini_model.clone());
    if !ai.has_keys() {
        tracing::warn!("не задан ни один ключ ИИ (GROQ_API_KEY / OPENROUTER_API_KEY / GEMINI_API_KEY)");
    }
    let port = cfg.port;

    let (bot_id, bot_username) = match tg.me().await {
        Some((id, u)) => {
            tracing::info!("бот: @{u}");
            (id, u)
        }
        None => {
            tracing::warn!("getMe не ответил — проверьте TELEGRAM_BOT_TOKEN и сеть");
            (0, String::new())
        }
    };
    db.clone().spawn_heartbeat_loop();
    if let Err(e) = tg.reset_menu_button().await {
        tracing::warn!("setChatMenuButton: {e}");
    }
    // меню команд: только /start и /settings
    if let Err(e) = tg.set_commands(&[("start", "Начать"), ("settings", "Настройки бота")]).await {
        tracing::warn!("setMyCommands: {e}");
    }

    let state = Arc::new(AppState::new(cfg, tg, db, ai, bot_id, bot_username));
    // память диалога в RAM: забываем чаты, где давно не писали
    let st_gc = state.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(600)).await;
            let n = st_gc.ai.history().purge_idle(crate::ai_logic::HISTORY_TTL);
            if n > 0 {
                tracing::debug!("забыто чатов: {n}");
            }
        }
    });
    let app = Router::new()
        .route("/webhook", post(webhook))
        .route("/health", get(health))
        .route("/", get(root))
        .route("/api/v1/chat", post(http_api::chat).options(http_api::preflight))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    tracing::info!("слушаю порт {port}");
    axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await?;
    Ok(())
}
