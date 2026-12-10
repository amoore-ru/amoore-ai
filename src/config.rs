//! Конфигурация из окружения. Имена переменных — те же, что у Python-бота (bot.py / db_bridge.py / ai_logic.py).
use anyhow::{bail, Result};
use std::env;

use crate::db_bridge::normalize_sb_url;

#[derive(Debug, Clone)]
pub struct Config {
    pub bot_token: String,
    /// Основатель (жёстко по OWNER_ID); 0 — не задан.
    pub owner_id: i64,
    pub webhook_secret: String,
    /// GROQ_API_KEY, GROQ_API_KEY_1…_9: порядок перечисления, дубли отброшены.
    pub groq_keys: Vec<String>,
    /// OPENROUTER_API_KEY, OPENROUTER_API_KEY_1…_9 — запасной провайдер ИИ (после Groq).
    pub openrouter_keys: Vec<String>,
    /// GEMINI_API_KEY, GEMINI_API_KEY_1…_9 — второй запасной провайдер.
    pub gemini_keys: Vec<String>,
    pub openrouter_model: String,
    pub gemini_model: String,
    pub supabase_url: String,
    pub supabase_key: String,
    pub port: u16,
}

fn var(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// PREFIX, PREFIX_1 … PREFIX_9: порядок перечисления, дубли отброшены.
pub fn collect_keys(prefix: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let names = std::iter::once(prefix.to_string()).chain((1..=9).map(|i| format!("{prefix}_{i}")));
    for n in names {
        if let Some(k) = var(&n) {
            if !out.contains(&k) {
                out.push(k);
            }
        }
    }
    out
}

fn first_of(names: &[&str]) -> String {
    names.iter().find_map(|n| var(n)).unwrap_or_default()
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let Some(bot_token) = var("TELEGRAM_BOT_TOKEN") else {
            bail!("не задан TELEGRAM_BOT_TOKEN");
        };
        let Some(webhook_secret) = var("WEBHOOK_SECRET") else {
            bail!("не задан WEBHOOK_SECRET (без него вебхук открыт для посторонних)");
        };

        let groq_keys = collect_keys("GROQ_API_KEY");
        let openrouter_keys = collect_keys("OPENROUTER_API_KEY");
        let gemini_keys = collect_keys("GEMINI_API_KEY");

        Ok(Self {
            bot_token,
            owner_id: var("OWNER_ID").and_then(|v| v.parse().ok()).unwrap_or(0),
            webhook_secret,
            groq_keys,
            openrouter_keys,
            gemini_keys,
            openrouter_model: var("OPENROUTER_MODEL").unwrap_or_else(|| "openai/gpt-oss-20b:free".to_string()),
            gemini_model: var("GEMINI_MODEL").unwrap_or_else(|| "gemini-2.0-flash".to_string()),
            supabase_url: normalize_sb_url(&first_of(&["SUPABASE_URL", "AMOORE_SUPABASE_URL"])),
            // service_role предпочтительнее: серверные записи; anon — запасной вариант с ограниченными правами
            supabase_key: first_of(&[
                "SUPABASE_SERVICE_ROLE_KEY",
                "SUPABASE_SERVICE_KEY",
                "SUPABASE_ANON_KEY",
                "AMOORE_SUPABASE_ANON",
            ]),
            port: var("PORT").and_then(|v| v.parse().ok()).unwrap_or(10000),
        })
    }

    pub fn is_owner(&self, user_id: i64) -> bool {
        self.owner_id != 0 && user_id == self.owner_id
    }
}
