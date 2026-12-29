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
pub struct Voice {
    pub file_id: String,
    #[serde(default)]
    pub duration: u32,
    #[serde(default)]
    pub file_size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Message {
    #[serde(default)]
    pub message_id: i64,
    pub chat: Chat,
    #[serde(default)]
    pub from: Option<User>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub voice: Option<Voice>,
    /// Заполнено у сообщений Telegram Business (business_message).
    #[serde(default)]
    pub business_connection_id: Option<String>,
    #[serde(default)]
    pub reply_to_message: Option<Box<Message>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CallbackQuery {
    pub id: String,
    #[serde(default)]
    pub from: Option<User>,
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub data: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InlineQuery {
    pub id: String,
    pub from: User,
    #[serde(default)]
    pub query: String,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct BusinessConnection {
    pub id: String,
    pub user: User,
    #[serde(default)]
    pub user_chat_id: i64,
    #[serde(default)]
    pub is_enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Update {
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub callback_query: Option<CallbackQuery>,
    #[serde(default)]
    pub inline_query: Option<InlineQuery>,
    #[serde(default)]
    pub business_connection: Option<BusinessConnection>,
    #[serde(default)]
    pub business_message: Option<Message>,
}

// ---------- утилиты ----------
/// Telegram режет сообщение на 4096; режем до 4000 символов (не байт).
pub fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Экранирование для parse_mode=HTML (& < >).
#[cfg(test)]
pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

// ---------- клиент Bot API ----------
#[derive(Clone)]
pub struct Tg {
    http: Client,
    base: String,
    file_base: String,
}

impl Tg {
    pub fn new(token: &str) -> Self {
        Self {
            http: Client::new(),
            base: format!("https://api.telegram.org/bot{token}"),
            file_base: format!("https://api.telegram.org/file/bot{token}"),
        }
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
        self.send_biz(chat_id, text, html, None).await
    }

    /// То же, но от имени бизнес-аккаунта (Telegram Business): business_connection_id.
    pub async fn send_biz(&self, chat_id: i64, text: &str, html: bool, biz: Option<&str>) -> Result<()> {
        if text.trim().is_empty() {
            return Ok(());
        }
        let mut body = json!({ "chat_id": chat_id, "text": truncate_chars(text, 4000) });
        if html {
            body["parse_mode"] = json!("HTML");
        }
        if let Some(b) = biz {
            body["business_connection_id"] = json!(b);
        }
        self.call("sendMessage", body).await.map(|_| ())
    }

    /// Сообщение с inline-клавиатурой → message_id.
    pub async fn send_keyboard(&self, chat_id: i64, text: &str, keyboard: Value) -> Result<i64> {
        let body = json!({ "chat_id": chat_id, "text": truncate_chars(text, 4000), "reply_markup": keyboard });
        let r = self.call("sendMessage", body).await?;
        Ok(r["message_id"].as_i64().unwrap_or(0))
    }

    /// Правка текста и клавиатуры существующего сообщения (панель /settings).
    pub async fn edit_keyboard(&self, chat_id: i64, message_id: i64, text: &str, keyboard: Value) -> Result<()> {
        let body = json!({ "chat_id": chat_id, "message_id": message_id, "text": truncate_chars(text, 4000), "reply_markup": keyboard });
        self.call("editMessageText", body).await.map(|_| ())
    }

    /// file_id → путь файла на серверах Telegram (getFile).
    pub async fn send_remove_keyboard(&self, chat_id: i64, text: &str) -> Result<()> {
        self.call("sendMessage", serde_json::json!({ "chat_id": chat_id, "text": truncate_chars(text, 4000), "reply_markup": { "remove_keyboard": true } })).await.map(|_| ())
    }

    /// Сбрасывает кнопку меню (в т.ч. старую web_app) на список команд.
    pub async fn reset_menu_button(&self) -> Result<()> {
        self.call("setChatMenuButton", serde_json::json!({ "menu_button": { "type": "commands" } })).await.map(|_| ())
    }

    pub async fn file_path(&self, file_id: &str) -> Result<String> {
        let r = self.call("getFile", json!({ "file_id": file_id })).await?;
        r["file_path"].as_str().map(|s| s.to_string()).ok_or_else(|| anyhow!("getFile: нет file_path"))
    }

    /// Скачивание файла по пути из getFile; не больше `max` байт.
    pub async fn download(&self, path: &str, max: u64) -> Result<Vec<u8>> {
        let resp = self
            .http
            .get(format!("{}/{}", self.file_base, path))
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| anyhow!("download: {}", e.without_url()))?;
        if !resp.status().is_success() {
            return Err(anyhow!("download: HTTP {}", resp.status().as_u16()));
        }
        if resp.content_length().map_or(false, |n| n > max) {
            return Err(anyhow!("download: файл больше {max} байт"));
        }
        let bytes = resp.bytes().await.map_err(|e| anyhow!("download: {}", e.without_url()))?;
        if bytes.len() as u64 > max {
            return Err(anyhow!("download: файл больше {max} байт"));
        }
        Ok(bytes.to_vec())
    }

    /// Владелец бизнес-подключения (user.id) по business_connection_id.
    pub async fn business_owner(&self, connection_id: &str) -> Result<i64> {
        let r = self.call("getBusinessConnection", json!({ "business_connection_id": connection_id })).await?;
        r["user"]["id"].as_i64().ok_or_else(|| anyhow!("getBusinessConnection: нет user.id"))
    }

    /// Ответ на inline-запрос: один результат-статья с текстом.
    pub async fn answer_inline(&self, query_id: &str, title: &str, text: &str) -> Result<()> {
        let results = if text.trim().is_empty() {
            json!([])
        } else {
            json!([{ "type": "article", "id": "1", "title": truncate_chars(title, 60), "description": truncate_chars(text, 100),
                     "input_message_content": { "message_text": truncate_chars(text, 4000) } }])
        };
        self.call("answerInlineQuery", json!({ "inline_query_id": query_id, "results": results, "cache_time": 0, "is_personal": true })).await.map(|_| ())
    }

    /// Меню команд бота: только /start и /settings (названия — служебные подписи Telegram, не ответы пользователю).
    pub async fn set_commands(&self, commands: &[(&str, &str)]) -> Result<()> {
        let list: Vec<Value> = commands.iter().map(|(c, d)| json!({ "command": c, "description": d })).collect();
        self.call("setMyCommands", json!({ "commands": list })).await.map(|_| ())
    }

    /// «печатает…» — индикатор на время ответа ИИ; ошибки не важны.
    pub async fn typing(&self, chat_id: i64) {
        let _ = self.call("sendChatAction", json!({ "chat_id": chat_id, "action": "typing" })).await;
    }

    /// «печатает…» в бизнес-чате.
    pub async fn typing_biz(&self, chat_id: i64, biz: &str) {
        let _ = self.call("sendChatAction", json!({ "chat_id": chat_id, "action": "typing", "business_connection_id": biz })).await;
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

    #[test]
    fn parses_business_message_voice_and_inline() {
        let raw = r#"{"update_id":10,"business_message":{"message_id":1,"business_connection_id":"bc1","chat":{"id":55,"type":"private"},
            "from":{"id":55,"is_bot":false,"first_name":"Клиент"},"voice":{"file_id":"f1","duration":7,"file_size":1000}}}"#;
        let u: Update = serde_json::from_str(raw).unwrap();
        let m = u.business_message.unwrap();
        assert_eq!(m.business_connection_id.as_deref(), Some("bc1"));
        assert_eq!(m.voice.unwrap().duration, 7);
        let q: Update = serde_json::from_str(r#"{"update_id":11,"inline_query":{"id":"q","from":{"id":1,"is_bot":false,"first_name":"X"},"query":"привет"}}"#).unwrap();
        assert_eq!(q.inline_query.unwrap().query, "привет");
        let c: Update = serde_json::from_str(r#"{"update_id":12,"business_connection":{"id":"bc1","user":{"id":9,"is_bot":false,"first_name":"Владелец"},"user_chat_id":9,"is_enabled":true}}"#).unwrap();
        assert_eq!(c.business_connection.unwrap().user.id, 9);
    }
}
