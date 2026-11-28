//! Транспорт Telegram: минимальные типы апдейта и тонкий клиент Bot API на reqwest.
//! Без teloxide: меньше зависимостей, нет привязки к версии чужого API, токен не попадает в логи.
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};

// ---------- типы входящего апдейта (только нужные поля; остальное serde игнорирует) ----------
#[derive(Debug, Clone, Deserialize)]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub first_name: String,
    #[serde(default)]
    pub last_name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Chat {
    pub id: i64,
    #[serde(rename = "type", default)]
    pub kind: String,
}

impl Chat {
    pub fn is_private(&self) -> bool {
        self.kind == "private"
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Message {
    pub chat: Chat,
    #[serde(default)]
    pub from: Option<User>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub reply_to_message: Option<Box<Message>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CallbackQuery {
    pub id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Update {
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub callback_query: Option<CallbackQuery>,
}

// ---------- утилиты ----------
/// Telegram режет сообщение на 4096; режем до 4000 символов (не байт).
pub fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Экранирование для parse_mode=HTML (& < >).
pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

// ---------- клиент Bot API ----------
#[derive(Clone)]
pub struct Tg {
    http: Client,
    base: String,
}

impl Tg {
    pub fn new(token: &str) -> Self {
        Self { http: Client::new(), base: format!("https://api.telegram.org/bot{token}") }
    }

    /// POST метод Bot API; в тексте ошибок URL (с токеном) отрезается.
    async fn call(&self, method: &str, body: Value) -> Result<Value> {
        let resp = self
            .http
            .post(format!("{}/{}", self.base, method))
            .json(&body)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| anyhow!("{}: {}", method, e.without_url()))?;
        let status = resp.status();
        let v: Value = resp
            .json()
            .await
            .map_err(|e| anyhow!("{}: ответ не JSON: {}", method, e.without_url()))?;
        if status.is_success() && v["ok"].as_bool() == Some(true) {
            Ok(v["result"].clone())
        } else {
            let desc = truncate_chars(v["description"].as_str().unwrap_or(""), 200);
            Err(anyhow!("{}: HTTP {} {}", method, status.as_u16(), desc))
        }
    }

    /// Отправка текста (до 4000 символов). html=true → parse_mode=HTML (текст нужно экранировать самому).
    pub async fn send(&self, chat_id: i64, text: &str, html: bool) -> Result<()> {
        if text.trim().is_empty() {
            return Ok(());
        }
        let mut body = json!({ "chat_id": chat_id, "text": truncate_chars(text, 4000) });
        if html {
            body["parse_mode"] = json!("HTML");
        }
        self.call("sendMessage", body).await.map(|_| ())
    }

    /// «печатает…» — индикатор на время ответа ИИ; ошибки не важны.
    pub async fn typing(&self, chat_id: i64) {
        let _ = self.call("sendChatAction", json!({ "chat_id": chat_id, "action": "typing" })).await;
    }

    /// Снять «часики» с inline-кнопки.
    pub async fn answer_callback(&self, id: &str) -> Result<()> {
        self.call("answerCallbackQuery", json!({ "callback_query_id": id })).await.map(|_| ())
    }

    /// getMe → (id, username) бота; None при ошибке.
    pub async fn me(&self) -> Option<(i64, String)> {
        let t0 = Instant::now();
        match self.call("getMe", json!({})).await {
            Ok(r) => {
                tracing::debug!("getMe за {} мс", t0.elapsed().as_millis());
                Some((r["id"].as_i64()?, r["username"].as_str().unwrap_or("").to_string()))
            }
            Err(e) => {
                tracing::warn!("{e}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_by_chars_not_bytes() {
        let s = "я".repeat(5000);
        assert_eq!(truncate_chars(&s, 4000).chars().count(), 4000);
        assert_eq!(truncate_chars("abc", 4000), "abc");
    }

    #[test]
    fn escapes_html() {
        assert_eq!(html_escape("<b>&</b>"), "&lt;b&gt;&amp;&lt;/b&gt;");
    }

    #[test]
    fn parses_private_message_update() {
        let raw = r#"{"update_id":1,"message":{"message_id":5,"date":1,"chat":{"id":42,"type":"private","first_name":"Аня"},
            "from":{"id":42,"is_bot":false,"first_name":"Аня","username":"anya"},"text":"привет"}}"#;
        let u: Update = serde_json::from_str(raw).unwrap();
        let m = u.message.unwrap();
        assert!(m.chat.is_private());
        assert_eq!(m.chat.id, 42);
        assert_eq!(m.text.as_deref(), Some("привет"));
        assert_eq!(m.from.unwrap().username.as_deref(), Some("anya"));
    }

    #[test]
    fn parses_group_reply_and_callback() {
        let raw = r#"{"update_id":2,"message":{"message_id":6,"chat":{"id":-100123,"type":"supergroup"},
            "from":{"id":7,"is_bot":false,"first_name":"Боб"},"text":"ответ",
            "reply_to_message":{"message_id":3,"chat":{"id":-100123,"type":"supergroup"},"from":{"id":99,"is_bot":true,"first_name":"amoore"},"text":"вопрос"}}}"#;
        let u: Update = serde_json::from_str(raw).unwrap();
        let m = u.message.unwrap();
        assert!(!m.chat.is_private());
        assert_eq!(m.reply_to_message.unwrap().from.unwrap().id, 99);

        let cb = r#"{"update_id":3,"callback_query":{"id":"abc","from":{"id":1,"is_bot":false,"first_name":"X"},"data":"help"}}"#;
        let u: Update = serde_json::from_str(cb).unwrap();
        assert_eq!(u.callback_query.unwrap().id, "abc");
    }

    #[test]
    fn unknown_update_kinds_parse_to_empty() {
        let u: Update = serde_json::from_str(r#"{"update_id":9,"edited_message":{"message_id":1}}"#).unwrap();
        assert!(u.message.is_none() && u.callback_query.is_none());
    }
}
