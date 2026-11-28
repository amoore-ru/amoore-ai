//! Роутер апдейтов. Логика без скриптованных отписок:
//! * /start — приветствие;
//! * любой другой текст → ai_logic (Groq) с памятью последних 20 сообщений;
//! * бот выключен (bot_status.is_online = false) → ответ всё равно пишет ИИ: «создатель выключил, скоро вернусь»;
//! * в группах отвечаем только на упоминание @бота или ответ на сообщение бота;
//! * лимит частоты — молчаливый (лишние сообщения просто пропускаются).
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::ai_logic::AiLogic;
use crate::config::Config;
use crate::db_bridge::DbBridge;
use crate::tg_api::{html_escape, truncate_chars, Message, Tg, Update};

/// В выключенном состоянии отвечаем ИИ не чаще раза в 30 с на чат (экономим токены, не спамим).
const OFFLINE_REPLY_EVERY: Duration = Duration::from_secs(30);

/// Общее состояние бота; живёт в Arc и раздаётся задачам.
pub struct AppState {
    pub cfg: Config,
    pub tg: Tg,
    pub db: Arc<DbBridge>,
    pub ai: AiLogic,
    pub limiter: RateLimiter,
    pub bot_id: i64,
    pub bot_username: String,
    offline_replied: Mutex<HashMap<i64, Instant>>,
}

impl AppState {
    pub fn new(cfg: Config, tg: Tg, db: Arc<DbBridge>, ai: AiLogic, bot_id: i64, bot_username: String) -> Self {
        Self {
            cfg,
            tg,
            db,
            ai,
            limiter: RateLimiter::default(),
            bot_id,
            bot_username,
            offline_replied: Mutex::new(HashMap::new()),
        }
    }
}

// ---------- ограничитель частоты (молчаливый) ----------
#[derive(Default)]
pub struct RateLimiter {
    map: Mutex<HashMap<i64, VecDeque<Instant>>>,
}

impl RateLimiter {
    /// true, если из этого чата за `window` уже пришло `limit` сообщений.
    pub fn limited_at(&self, chat_id: i64, now: Instant, limit: usize, window: Duration) -> bool {
        let mut map = self.map.lock().unwrap();
        let q = map.entry(chat_id).or_default();
        while let Some(front) = q.front() {
            if now.saturating_duration_since(*front) > window {
                q.pop_front();
            } else {
                break;
            }
        }
        if q.len() >= limit {
            return true;
        }
        q.push_back(now);
        false
    }

    pub fn limited(&self, chat_id: i64) -> bool {
        self.limited_at(chat_id, Instant::now(), 20, Duration::from_secs(60))
    }
}

// ---------- разбор команд ----------
/// "/Start@amoore_bot a b" → ("/start", ["a", "b"]); русский алиас /старт приводится к /start.
pub fn parse_command(text: &str) -> Option<(String, Vec<&str>)> {
    if !text.starts_with('/') {
        return None;
    }
    let mut parts = text.split_whitespace();
    let first = parts.next()?;
    let cmd = first.split('@').next().unwrap_or(first).to_lowercase();
    let cmd = if cmd == "/старт" { "/start".to_string() } else { cmd };
    Some((cmd, parts.collect()))
}

// ---------- /start ----------
pub fn start_text(first_name: &str) -> String {
    let name = if first_name.trim().is_empty() { "друг" } else { first_name };
    format!("Привет, {}! 👋 Я amoore — твоя ИИ-подруга. Просто пиши мне, о чём хочешь поговорить.", html_escape(name))
}

async fn cmd_start(st: &AppState, chat_id: i64, first_name: &str) {
    if let Err(e) = st.tg.send(chat_id, &start_text(first_name), true).await {
        tracing::warn!("/start: sendMessage: {e}");
    }
}

// ---------- ответы ИИ ----------
async fn ai_reply(st: &AppState, chat_id: i64, first_name: &str, text: &str) {
    st.tg.typing(chat_id).await;
    match st.ai.reply(chat_id, first_name, text).await {
        Ok(answer) => {
            if let Err(e) = st.tg.send(chat_id, &answer, false).await {
                tracing::warn!("ответ не отправлен: {e}");
            }
        }
        Err(e) => tracing::warn!("ИИ-ответ не получен: {e}"),
    }
}

/// Бот выключен: ответ пишет ИИ. Если ИИ недоступен — молчим (скриптовых отписок нет).
async fn offline_reply(st: &AppState, chat_id: i64, first_name: &str, text: &str) {
    let due = {
        let mut seen = st.offline_replied.lock().unwrap();
        let due = seen.get(&chat_id).map_or(true, |t| t.elapsed() >= OFFLINE_REPLY_EVERY);
        if due {
            seen.insert(chat_id, Instant::now());
        }
        due
    };
    if !due {
        return;
    }
    st.tg.typing(chat_id).await;
    match st.ai.offline_reply(first_name, text).await {
        Ok(answer) => {
            if let Err(e) = st.tg.send(chat_id, &answer, false).await {
                tracing::warn!("офлайн-ответ не отправлен: {e}");
            }
        }
        Err(e) => tracing::warn!("офлайн-ответ ИИ не получен: {e}"),
    }
}

/// В группе бот реагирует только на @упоминание или ответ на своё сообщение.
fn is_addressed(st: &AppState, msg: &Message, text: &str) -> bool {
    let replied_to_bot = msg
        .reply_to_message
        .as_ref()
        .and_then(|r| r.from.as_ref())
        .map_or(false, |u| st.bot_id != 0 && u.id == st.bot_id);
    let mention = !st.bot_username.is_empty()
        && text.to_lowercase().contains(&format!("@{}", st.bot_username.to_lowercase()));
    replied_to_bot || mention
}

// ---------- точка входа для апдейта ----------
pub async fn handle_update(st: Arc<AppState>, update: Update) {
    if let Some(cq) = update.callback_query {
        // Снимаем «часики» с кнопки; своих inline-кнопок у бота сейчас нет.
        if let Err(e) = st.tg.answer_callback(&cq.id).await {
            tracing::debug!("answerCallbackQuery: {e}");
        }
        return;
    }
    if let Some(msg) = update.message {
        handle_message(&st, msg).await;
    }
}

async fn handle_message(st: &Arc<AppState>, msg: Message) {
    let Some(user) = msg.from.as_ref() else { return };
    if user.is_bot {
        return;
    }
    let chat_id = msg.chat.id;
    let user_id = user.id;
    let first_name = user.first_name.clone();
    let private = msg.chat.is_private();

    // подписчики для сервисных объявлений — только личные чаты
    if private {
        let db = st.db.clone();
        let username = user.username.clone().unwrap_or_default();
        let last_name = user.last_name.clone().unwrap_or_default();
        let first = first_name.clone();
        tokio::spawn(async move {
            db.register_subscriber(user_id, chat_id, &username, &first, &last_name).await;
        });
    }

    let Some(text) = msg.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) else { return };
    if st.limiter.limited(chat_id) {
        return;
    }
    if !private && !is_addressed(st, &msg, text) {
        return;
    }
    let text = truncate_chars(text, 4000);

    // выключен → отвечает ИИ (Основатель проходит всегда)
    if !st.db.is_online().await && !st.cfg.is_owner(user_id) {
        offline_reply(st, chat_id, &first_name, &text).await;
        return;
    }

    let is_start = parse_command(&text).map_or(false, |(cmd, _)| cmd == "/start");
    if is_start {
        cmd_start(st, chat_id, &first_name).await;
        return;
    }
    ai_reply(st, chat_id, &first_name, &text).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_command_with_bot_suffix_and_args() {
        let (cmd, args) = parse_command("/Start@amoore_bot  a   b").unwrap();
        assert_eq!(cmd, "/start");
        assert_eq!(args, vec!["a", "b"]);
    }

    #[test]
    fn russian_alias_maps_to_start() {
        assert_eq!(parse_command("/старт").unwrap().0, "/start");
    }

    #[test]
    fn plain_text_is_not_a_command() {
        assert!(parse_command("привет /start").is_none());
        assert!(parse_command("").is_none());
    }

    #[test]
    fn other_slash_text_stays_a_command_but_not_start() {
        // любой не-/start текст уходит в ИИ: проверяем только, что /start распознаётся точно
        assert_eq!(parse_command("/help").unwrap().0, "/help");
    }

    #[test]
    fn start_text_escapes_html_and_defaults_name() {
        assert!(start_text("<b>Аня</b>").starts_with("Привет, &lt;b&gt;Аня&lt;/b&gt;! 👋 Я amoore"));
        assert!(start_text("  ").starts_with("Привет, друг! 👋"));
    }

    #[test]
    fn limiter_blocks_after_limit_and_recovers() {
        let rl = RateLimiter::default();
        let t0 = Instant::now();
        let w = Duration::from_secs(60);
        for _ in 0..20 {
            assert!(!rl.limited_at(7, t0, 20, w));
        }
        assert!(rl.limited_at(7, t0, 20, w));
        assert!(!rl.limited_at(8, t0, 20, w)); // другой чат не затронут
        assert!(!rl.limited_at(7, t0 + Duration::from_secs(61), 20, w));
    }
}
