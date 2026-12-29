//! Роутер апдейтов v6.5. Без скриптованных отписок: любой текст (личка, группа, Business, голос) идёт в ИИ.
//! * команды только /start и /settings; остальной текст с «/» — обычная реплика для ИИ;
//! * /settings — панель inline-кнопок (тон личных сообщений и Business); без привязки — код привязки Telegram;
//! * Telegram Business: business_connection / business_message, приветствие нового клиента генерирует ИИ;
//! * голосовые → Groq Whisper → текст; inline-режим; память: RAM (20 сообщений) + выжимка + факты в Supabase;
//! * если упали все провайдеры ИИ — пользователь не получает ничего, ошибка уходит владельцу (антиспам по причине).
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::ai_logic::{AiLogic, ChatMessage, STT_MAX_BYTES, STT_MAX_SECS};
use crate::config::Config;
use crate::db_bridge::DbBridge;
use crate::persona::{build_system_prompt, Mode, Persona};
use crate::tg_api::{truncate_chars, BusinessConnection, CallbackQuery, InlineQuery, Message, Tg, Update};

/// В выключенном состоянии отвечаем ИИ не чаще раза в 30 с на чат (экономим токены, не спамим).
const OFFLINE_REPLY_EVERY: Duration = Duration::from_secs(30);
/// Настройки пользователя читаются из Supabase не чаще раза в 60 с.
const PERSONA_TTL: Duration = Duration::from_secs(60);
/// Сообщение владельцу об одной и той же причине — не чаще раза в 15 минут.
const ALERT_EVERY: Duration = Duration::from_secs(15 * 60);
/// Факты о человеке извлекаются раз в N реплик.
const FACTS_EVERY: u32 = 4;
/// История Business-чатов хранится отдельно от личных (ключ = chat_id + смещение).
const BIZ_OFFSET: i64 = 1 << 52;

type PersonaEntry = (Instant, Persona, Option<String>);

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
    persona_cache: Mutex<HashMap<(i64, Mode), PersonaEntry>>,
    alerts: Mutex<HashMap<String, Instant>>,
    biz_owner: Mutex<HashMap<String, i64>>,
    pending: Mutex<HashMap<i64, (Mode, usize)>>,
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
            persona_cache: Mutex::new(HashMap::new()),
            alerts: Mutex::new(HashMap::new()),
            biz_owner: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// Настройки тона (кэш 60 с) и id аккаунта amoore id, привязанного к этому Telegram.
    pub async fn persona_for(&self, tg_id: i64, mode: Mode) -> (Persona, Option<String>) {
        {
            let cache = self.persona_cache.lock().unwrap();
            if let Some((t, p, u)) = cache.get(&(tg_id, mode)) {
                if t.elapsed() < PERSONA_TTL {
                    return (p.clone(), u.clone());
                }
            }
        }
        let uid = self.db.profile_id_by_telegram(tg_id).await;
        let persona = match &uid {
            Some(u) => self.db.bot_settings(u, mode.as_str()).await.map(|r| Persona::from_row(&r)).unwrap_or_default(),
            None => Persona::default(),
        };
        self.persona_cache.lock().unwrap().insert((tg_id, mode), (Instant::now(), persona.clone(), uid.clone()));
        (persona, uid)
    }

    fn forget_persona(&self, tg_id: i64) {
        self.persona_cache.lock().unwrap().retain(|k, _| k.0 != tg_id);
    }

    /// Ошибка владельцу в Telegram (+ запись в bot_logs), не чаще раза в ALERT_EVERY на одну причину.
    pub async fn alert_owner(&self, reason: &str, details: &str) {
        tracing::warn!("{reason}: {details}");
        let due = {
            let mut m = self.alerts.lock().unwrap();
            let due = m.get(reason).map_or(true, |t| t.elapsed() >= ALERT_EVERY);
            if due {
                m.insert(reason.to_string(), Instant::now());
            }
            due
        };
        if !due {
            return;
        }
        self.db.log("error", reason, details).await;
        if self.cfg.owner_id != 0 {
            let text = format!("[amoore bot] {reason}\n{}", truncate_chars(details, 1500));
            let _ = self.tg.send(self.cfg.owner_id, &text, false).await;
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
/// "/Settings@amoore_bot a b" → ("/settings", ["a", "b"]); русские алиасы /старт, /настройки приводятся к латинским.
pub fn parse_command(text: &str) -> Option<(String, Vec<&str>)> {
    if !text.starts_with('/') {
        return None;
    }
    let mut parts = text.split_whitespace();
    let first = parts.next()?;
    let cmd = first.split('@').next().unwrap_or(first).to_lowercase();
    let cmd = match cmd.as_str() {
        "/старт" => "/start".to_string(),
        "/настройки" => "/settings".to_string(),
        _ => cmd,
    };
    Some((cmd, parts.collect()))
}

// ---------- панель /settings ----------
pub const SLIDERS: [(&str, &str); 4] = [("formality", "🎩 Официальность"), ("responsiveness", "⚡️ Отзывчивость"), ("sincerity", "🤍 Искренность"), ("artistry", "🎨 Художественность")];

/// Только целое 0–100 (допускается знак %).
pub fn parse_value(t: &str) -> Option<i64> {
    t.trim().trim_end_matches('%').trim().parse::<i64>().ok().filter(|v| (0..=100).contains(v))
}
fn value(p: &Persona, i: usize) -> i64 {
    [p.formality, p.responsiveness, p.sincerity, p.artistry][i]
}
fn bar(v: i64) -> String {
    let n = ((v + 5) / 10) as usize;
    format!("{}{}", "▰".repeat(n), "▱".repeat(10 - n))
}
fn code(m: Mode) -> &'static str {
    if m == Mode::Business { "b" } else { "p" }
}
fn btn(text: &str, data: &str) -> Value {
    json!({ "text": text, "callback_data": data })
}
fn home() -> (String, Value) {
    ("✨ amoore\n\nПросто пишите мне. Характер настраивается ниже.".into(), json!({ "inline_keyboard": [[btn("⚙️ Настройки", "settings")]] }))
}
fn menu() -> (String, Value) {
    ("⚙️ Настройки\n\nВыберите раздел".into(), json!({ "inline_keyboard": [
        [btn("💬 Личные сообщения", "m:p")], [btn("💼 Telegram Business", "m:b")],
        [btn("🧠 Память бота", "mem")], [btn("⬅️ Назад", "home")]] }))
}
fn screen(m: Mode, p: &Persona) -> (String, Value) {
    let mut t = String::from(if m == Mode::Business { "💼 Telegram Business\n" } else { "💬 Личные сообщения\n" });
    let mut b = Vec::new();
    for (i, (_, label)) in SLIDERS.iter().enumerate() {
        let v = value(p, i);
        t.push_str(&format!("\n{label} · {v}\n{}\n", bar(v)));
        b.push(btn(label, &format!("e:{}:{i}", code(m))));
    }
    t.push_str("\nНажмите на параметр, чтобы изменить.");
    (t, json!({ "inline_keyboard": [[b[0], b[1]], [b[2], b[3]], [btn("⬅️ Назад", "menu")]] }))
}
fn ask(m: Mode, i: usize, cur: i64) -> (String, Value) {
    (format!("{} (0–100): текущее значение {cur}.\nНапишите цифру, чтобы изменить.", SLIDERS[i].1),
     json!({ "inline_keyboard": [[btn("⬅️ Назад", &format!("m:{}", code(m)))]] }))
}
fn memory(on: bool) -> (String, Value) {
    (format!("🧠 Память бота\n\nСейчас: {}", if on { "включена ✅" } else { "выключена 🚫" }),
     json!({ "inline_keyboard": [[btn(if on { "🚫 Выключить" } else { "✅ Включить" }, if on { "mem:0" } else { "mem:1" })], [btn("⬅️ Назад", "menu")]] }))
}
/// Экран для Telegram, не привязанного к amoore id: код привязки вместо молчания (раньше кнопка «Настройки» у таких людей «не работала»).
fn link_screen(code: &str) -> (String, Value) {
    (format!("🔗 Сначала привяжем Telegram к amoore id\n\nОткройте amoore → профиль → раздел «Telegram» и введите код:\n\n{code}\n\nКод действует 15 минут. После привязки здесь появятся настройки: Личные сообщения, Business и Память."),
     json!({ "inline_keyboard": [[btn("🔄 Я ввёл(а) код", "settings")], [btn("⬅️ Назад", "home")]] }))
}
fn link_failed() -> (String, Value) {
    ("⚠️ Не получилось создать код привязки. Попробуйте ещё раз через минуту.".into(),
     json!({ "inline_keyboard": [[btn("🔄 Повторить", "settings")], [btn("⬅️ Назад", "home")]] }))
}
async fn load(st: &AppState, uid: &str, m: Mode) -> Persona {
    st.db.bot_settings(uid, m.as_str()).await.map(|r| Persona::from_row(&r)).unwrap_or_default()
}

/// Ввод значения после нажатия на параметр. Ошибку объясняет ИИ, ожидание остаётся.
async fn handle_value(st: &AppState, chat_id: i64, user_id: i64, name: &str, m: Mode, i: usize, text: &str) {
    let Some(uid) = st.db.profile_id_by_telegram(user_id).await else { return };
    let Some(v) = parse_value(text) else {
        let (p, _) = st.persona_for(user_id, Mode::Private).await;
        let sys = format!("{}\n\nПользователь ошибся при вводе числа для настройки (он ввел: {}). Сгенерируй ответ в своем стиле, объясни, что нужно ввести число от 0 до 100, и попроси попробовать снова.", private_system(&p, name, &[], ""), truncate_chars(text, 200));
        let kb = json!({ "inline_keyboard": [[btn("🔁 Повторить", &format!("e:{}:{i}", code(m))), btn("⬅️ Назад", &format!("m:{}", code(m)))]] });
        match st.ai.once(&sys, text, 0.8).await {
            Ok(t) => { let _ = st.tg.send_keyboard(chat_id, &t, kb).await; }
            Err(e) => st.alert_owner("ИИ недоступен (настройки)", &e.to_string()).await,
        }
        return;
    };
    let mut patch = serde_json::Map::new();
    patch.insert(SLIDERS[i].0.to_string(), json!(v));
    if !st.db.save_bot_settings(&uid, m.as_str(), Value::Object(patch)).await {
        st.alert_owner("Настройка не сохранилась", "bot_settings: проверьте миграцию 010").await;
        return;
    }
    st.pending.lock().unwrap().remove(&user_id);
    st.forget_persona(user_id);
    let (t, kb) = screen(m, &load(st, &uid, m).await);
    let _ = st.tg.send_keyboard(chat_id, &t, kb).await;
}

// ---------- вспомогательное ----------
fn private_system(persona: &Persona, name: &str, facts: &[String], summary: &str) -> String {
    build_system_prompt(Mode::Private, persona, name, facts, summary)
}

async fn send_logged(st: &AppState, chat_id: i64, text: &str, biz: Option<&str>) {
    if let Err(e) = st.tg.send_biz(chat_id, text, false, biz).await {
        tracing::warn!("ответ не отправлен: {e}");
    }
}

/// Что пришло от человека: текст (в т.ч. распознанный голос), ситуация, о которой ИИ должен сообщить, или ничего.
enum Incoming {
    Text(String),
    Note(String),
    Skip,
}

async fn incoming(st: &AppState, msg: &Message) -> Incoming {
    if let Some(t) = msg.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        return Incoming::Text(truncate_chars(t, 4000));
    }
    let Some(v) = msg.voice.as_ref() else { return Incoming::Skip };
    if v.duration > STT_MAX_SECS || v.file_size.map_or(false, |n| n > STT_MAX_BYTES) {
        return Incoming::Note(format!("Собеседник прислал голосовое сообщение длиннее {STT_MAX_SECS} секунд или слишком тяжёлое. Попроси записать короче или написать текстом."));
    }
    let bytes = match st.tg.file_path(&v.file_id).await {
        Ok(path) => st.tg.download(&path, STT_MAX_BYTES).await,
        Err(e) => Err(e),
    };
    let bytes = match bytes {
        Ok(b) => b,
        Err(e) => {
            st.alert_owner("Голосовое: не скачалось", &e.to_string()).await;
            return Incoming::Note("Голосовое сообщение не удалось получить. Попроси прислать его ещё раз или написать текстом.".to_string());
        }
    };
    match st.ai.transcribe(bytes).await {
        Ok(t) => Incoming::Text(truncate_chars(&t, 4000)),
        Err(e) => {
            st.alert_owner("Голосовое: не распознано", &e.to_string()).await;
            Incoming::Note("Голосовое сообщение не удалось распознать. Попроси написать текстом.".to_string())
        }
    }
}

/// После ответа: выжимка вытесненной части диалога и (раз в N реплик) факты о человеке в user_memory.
pub(crate) async fn after_reply(st: Arc<AppState>, key: i64, uid: Option<String>, dropped: Vec<ChatMessage>) {
    if !dropped.is_empty() {
        let prev = st.ai.history().summary(key);
        match st.ai.summarize(&prev, &dropped).await {
            Ok(s) => {
                if let Some(u) = &uid {
                    if st.db.memory_enabled(u).await {
                        st.db.save_summary(key, &s).await;
                    }
                }
                st.ai.history().set_summary(key, s)
            }
            Err(e) => tracing::debug!("выжимка: {e}"),
        }
    }
    let Some(u) = uid else { return };
    if !st.ai.history().facts_due(key, FACTS_EVERY) || !st.db.memory_enabled(&u).await {
        return;
    }
    let known = st.db.facts(&u).await;
    let recent = st.ai.history().get(key);
    let start = recent.len().saturating_sub(8);
    match st.ai.extract_facts(&known, &recent[start..]).await {
        Ok(f) => {
            st.db.add_facts(&u, &f).await;
        }
        Err(e) => tracing::debug!("факты: {e}"),
    }
}

// ---------- команды ----------
async fn cmd_start(st: &AppState, chat_id: i64, user_id: i64, first_name: &str) {
    st.tg.typing(chat_id).await;
    let (persona, _) = st.persona_for(user_id, Mode::Private).await;
    let sys = format!(
        "{}\n\nСобеседник только что нажал /start. Поприветствуй его, коротко представься и скажи, что можно просто писать сюда, а тон ответов настраивается командой /settings. Без списков.",
        private_system(&persona, first_name, &[], "")
    );
    match st.ai.once(&sys, "/start", 0.8).await {
        // v6.5.2: у бота нет нижней клавиатуры вообще. remove_keyboard стирает ту, что осталась в клиенте от старых версий
        Ok(t) => { let _ = st.tg.send_remove_keyboard(chat_id, &t).await; }
        Err(e) => {
            st.alert_owner("ИИ недоступен (/start)", &e.to_string()).await;
            let _ = st.tg.send_remove_keyboard(chat_id, "✨ amoore на связи").await;   // клавиатуру убираем в любом случае
        }
    }
    let (t, kb) = home();
    let _ = st.tg.send_keyboard(chat_id, &t, kb).await;
}

async fn cmd_settings(st: &AppState, chat_id: i64, user_id: i64, first_name: &str) {
    let (persona, uid) = st.persona_for(user_id, Mode::Private).await;
    if uid.is_none() {
        // Telegram не привязан к amoore id: выдаём код привязки (15 минут), ИИ объясняет, куда его ввести
        let Some(code) = st.db.create_link_code(user_id).await else {
            st.alert_owner("Код привязки не создан", "tg_link_codes: ошибка записи").await;
            return;
        };
        let sys = format!(
            "{}\n\nСобеседник открыл /settings, но его Telegram ещё не привязан к аккаунту amoore id. Объясни: нужно открыть amoore, зайти в профиль, раздел «Telegram» и ввести код {code}. Код действует 15 минут. Приведи код без изменений.",
            private_system(&persona, first_name, &[], "")
        );
        match st.ai.once(&sys, "/settings", 0.5).await {
            Ok(t) => send_logged(st, chat_id, &t, None).await,
            Err(e) => st.alert_owner("ИИ недоступен (/settings)", &e.to_string()).await,
        }
        return;
    }
    let (t, kb) = menu();
    if let Err(e) = st.tg.send_keyboard(chat_id, &t, kb).await {
        tracing::warn!("/settings: {e}");
    }
}

async fn handle_callback(st: &Arc<AppState>, cq: CallbackQuery) {
    let _ = st.tg.answer_callback(&cq.id).await;
    let (Some(from), Some(msg), Some(data)) = (cq.from.as_ref(), cq.message.as_ref(), cq.data.as_deref()) else { return };
    if !msg.chat.is_private() { return; }
    st.pending.lock().unwrap().remove(&from.id);
    let mode = |c: &str| if c == "b" { Mode::Business } else { Mode::Private };
    // «Назад» на главный экран работает без привязки аккаунта
    let uid = match st.db.profile_id_by_telegram(from.id).await {
        Some(u) => u,
        None => {
            let (text, kb) = if data == "home" {
                home()
            } else {
                match st.db.create_link_code(from.id).await {
                    Some(code) => link_screen(&code),
                    None => {
                        st.alert_owner("Код привязки не создан", "tg_link_codes: ошибка записи (кнопка «Настройки»)").await;
                        link_failed()
                    }
                }
            };
            edit_or_send(st, msg.chat.id, msg.message_id, &text, kb).await;
            return;
        }
    };
    let (text, kb) = match data.split(':').collect::<Vec<_>>().as_slice() {
        ["home"] => home(),
        ["settings"] | ["menu"] => menu(),
        ["m", c] => screen(mode(c), &load(st, &uid, mode(c)).await),
        ["e", c, i] => {
            let Some(i) = i.parse::<usize>().ok().filter(|i| *i < 4) else { return };
            let p = load(st, &uid, mode(c)).await;
            st.pending.lock().unwrap().insert(from.id, (mode(c), i));
            ask(mode(c), i, value(&p, i))
        }
        ["mem"] => memory(st.db.memory_enabled(&uid).await),
        ["mem", v] => {
            st.db.set_memory(&uid, *v == "1").await;
            memory(st.db.memory_enabled(&uid).await)
        }
        _ => menu(),
    };
    edit_or_send(st, msg.chat.id, msg.message_id, &text, kb).await;
}

/// Редактирует сообщение с кнопкой; если Telegram не дал (сообщение удалено/слишком старое) — шлёт новое.
/// Ответ «message is not modified» (повторное нажатие) — не ошибка.
async fn edit_or_send(st: &AppState, chat_id: i64, message_id: i64, text: &str, kb: Value) {
    if let Err(e) = st.tg.edit_keyboard(chat_id, message_id, text, kb.clone()).await {
        if e.to_string().contains("not modified") {
            return;
        }
        tracing::warn!("editMessageText: {e}");
        let _ = st.tg.send_keyboard(chat_id, text, kb).await;
    }
}

// ---------- inline-режим ----------
async fn handle_inline(st: &Arc<AppState>, iq: InlineQuery) {
    let q = iq.query.trim().to_string();
    if q.chars().count() < 3 || st.limiter.limited(iq.from.id) {
        let _ = st.tg.answer_inline(&iq.id, "", "").await;
        return;
    }
    let (persona, _) = st.persona_for(iq.from.id, Mode::Private).await;
    let sys = format!("{}\n\nЭто inline-запрос: дай один готовый короткий ответ или текст, который человек сразу отправит в чат.", private_system(&persona, &iq.from.first_name, &[], ""));
    match tokio::time::timeout(Duration::from_secs(8), st.ai.once(&sys, &truncate_chars(&q, 500), 0.7)).await {
        Ok(Ok(t)) => {
            let _ = st.tg.answer_inline(&iq.id, "Ответить", &t).await;
        }
        Ok(Err(e)) => st.alert_owner("ИИ недоступен (inline)", &e.to_string()).await,
        Err(_) => {
            let _ = st.tg.answer_inline(&iq.id, "", "").await;
        }
    }
}

// ---------- Telegram Business ----------
async fn remember_connection(st: &AppState, bc: BusinessConnection) {
    st.biz_owner.lock().unwrap().insert(bc.id.clone(), bc.user.id);
}

async fn owner_of(st: &AppState, conn: &str) -> Option<i64> {
    if let Some(o) = st.biz_owner.lock().unwrap().get(conn).copied() {
        return Some(o);
    }
    match st.tg.business_owner(conn).await {
        Ok(o) => {
            st.biz_owner.lock().unwrap().insert(conn.to_string(), o);
            Some(o)
        }
        Err(e) => {
            st.alert_owner("Business: владелец подключения не найден", &e.to_string()).await;
            None
        }
    }
}

async fn handle_business(st: &Arc<AppState>, msg: Message) {
    let Some(conn) = msg.business_connection_id.clone() else { return };
    let Some(client) = msg.from.as_ref() else { return };
    if client.is_bot {
        return;
    }
    let Some(owner) = owner_of(st, &conn).await else { return };
    if client.id == owner {
        return; // пишет сам владелец бизнес-аккаунта — не отвечаем себе
    }
    let chat_id = msg.chat.id;
    if st.limiter.limited(chat_id + BIZ_OFFSET) {
        return;
    }
    let first_name = client.first_name.clone();
    let (persona, _) = st.persona_for(owner, Mode::Business).await;
    let key = chat_id + BIZ_OFFSET;
    let summary = st.ai.history().summary(key);
    let mut sys = build_system_prompt(Mode::Business, &persona, &first_name, &[], &summary);
    let text = match incoming(st, &msg).await {
        Incoming::Text(t) => t,
        Incoming::Note(n) => {
            sys.push_str(&format!("\n\n{n}"));
            st.tg.typing_biz(chat_id, &conn).await;
            match st.ai.once(&sys, "(голосовое сообщение)", 0.6).await {
                Ok(t) => send_logged(st, chat_id, &t, Some(&conn)).await,
                Err(e) => st.alert_owner("ИИ недоступен (Business)", &e.to_string()).await,
            }
            return;
        }
        Incoming::Skip => return,
    };
    // «первое сообщение» определяется по БД (переживает перезапуск); при сбое БД не приветствуем повторно
    if st.db.first_contact(owner, chat_id).await.unwrap_or(false) {
        sys.push_str("\n\nЭто первое обращение этого клиента: сначала тепло поприветствуй его от лица компании (назови компанию, если она указана, и упомяни сайт, если он указан), затем ответь по существу.");
    }
    st.tg.typing_biz(chat_id, &conn).await;
    match st.ai.reply(key, &sys, &text).await {
        Ok(r) => {
            send_logged(st, chat_id, &r.text, Some(&conn)).await;
            tokio::spawn(after_reply(st.clone(), key, None, r.dropped));
        }
        Err(e) => st.alert_owner("ИИ недоступен (Business)", &e.to_string()).await,
    }
}

// ---------- личные чаты и группы ----------
/// Бот выключен: ответ пишет ИИ. Если ИИ недоступен — молчим, ошибка уходит владельцу.
async fn offline_reply(st: &AppState, chat_id: i64, user_id: i64, first_name: &str, text: &str) {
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
    let (persona, _) = st.persona_for(user_id, Mode::Private).await;
    match st.ai.offline_reply(&private_system(&persona, first_name, &[], ""), text).await {
        Ok(answer) => send_logged(st, chat_id, &answer, None).await,
        Err(e) => st.alert_owner("ИИ недоступен (офлайн-режим)", &e.to_string()).await,
    }
}

/// В группе бот реагирует только на @упоминание или ответ на своё сообщение.
fn is_addressed(st: &AppState, msg: &Message, text: &str) -> bool {
    let replied_to_bot = msg
        .reply_to_message
        .as_ref()
        .and_then(|r| r.from.as_ref())
        .map_or(false, |u| st.bot_id != 0 && u.id == st.bot_id);
    let mention = !st.bot_username.is_empty() && text.to_lowercase().contains(&format!("@{}", st.bot_username.to_lowercase()));
    replied_to_bot || mention
}

// ---------- точка входа для апдейта ----------
pub async fn handle_update(st: Arc<AppState>, update: Update) {
    if let Some(cq) = update.callback_query {
        handle_callback(&st, cq).await;
        return;
    }
    if let Some(iq) = update.inline_query {
        handle_inline(&st, iq).await;
        return;
    }
    if let Some(bc) = update.business_connection {
        remember_connection(&st, bc).await;
        return;
    }
    if let Some(bm) = update.business_message {
        handle_business(&st, bm).await;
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

    if msg.text.is_none() && msg.voice.is_none() {
        return;
    }
    if st.limiter.limited(chat_id) {
        return;
    }
    // в группах — только упоминание или ответ боту (голосовые в группах не обрабатываем)
    if !private {
        let Some(t) = msg.text.as_deref() else { return };
        if !is_addressed(st, &msg, t) {
            return;
        }
    }

    let text = match incoming(st, &msg).await {
        Incoming::Text(t) => t,
        Incoming::Note(n) => {
            let (persona, _) = st.persona_for(user_id, Mode::Private).await;
            let sys = format!("{}\n\n{n}", private_system(&persona, &first_name, &[], ""));
            match st.ai.once(&sys, "(голосовое сообщение)", 0.6).await {
                Ok(t) => send_logged(st, chat_id, &t, None).await,
                Err(e) => st.alert_owner("ИИ недоступен (голосовое)", &e.to_string()).await,
            }
            return;
        }
        Incoming::Skip => return,
    };

    // выключен → отвечает ИИ (Основатель проходит всегда)
    if !st.db.is_online().await && !st.cfg.is_owner(user_id) {
        offline_reply(st, chat_id, user_id, &first_name, &text).await;
        return;
    }

    if private {
        if parse_command(&text).is_some() {
            st.pending.lock().unwrap().remove(&user_id);
        } else {
            let waiting = st.pending.lock().unwrap().get(&user_id).copied();
            if let Some((m, i)) = waiting {
                handle_value(st, chat_id, user_id, &first_name, m, i, &text).await;
                return;
            }
        }
        match parse_command(&text).map(|(c, _)| c).as_deref() {
            Some("/start") => {
                cmd_start(st, chat_id, user_id, &first_name).await;
                return;
            }
            Some("/settings") => {
                cmd_settings(st, chat_id, user_id, &first_name).await;
                return;
            }
            _ => {}
        }
    }

    // обычная реплика → ИИ с настройками, фактами и выжимкой
    st.tg.typing(chat_id).await;
    let (persona, uid) = st.persona_for(user_id, Mode::Private).await;
    let facts = match &uid {
        Some(u) if st.db.memory_enabled(u).await => st.db.facts(u).await,
        _ => Vec::new(),
    };
    if let Some(u) = &uid {
        if st.ai.history().get(chat_id).is_empty() {
            st.ai.history().restore(chat_id, st.db.recent_chat(u).await);
            if st.db.memory_enabled(u).await {
                if let Some(s) = st.db.load_summary(chat_id).await {
                    st.ai.history().set_summary(chat_id, s);
                }
            }
        }
    }
    let summary = st.ai.history().summary(chat_id);
    let sys = private_system(&persona, &first_name, &facts, &summary) + crate::ai_logic::answer_rules() + &st.db.news_block().await;
    match st.ai.reply(chat_id, &sys, &text).await {
        Ok(r) => {
            send_logged(st, chat_id, &r.text, None).await;
            if let Some(u) = &uid {
                st.db.save_exchange(u, "telegram", &text, &r.text).await;
            }
            tokio::spawn(after_reply(st.clone(), chat_id, uid, r.dropped));
        }
        Err(e) => st.alert_owner("ИИ недоступен", &e.to_string()).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_command_with_bot_suffix_and_args() {
        let (cmd, args) = parse_command("/Settings@amoore_bot  a   b").unwrap();
        assert_eq!(cmd, "/settings");
        assert_eq!(args, vec!["a", "b"]);
    }

    #[test]
    fn russian_aliases_map_to_commands() {
        assert_eq!(parse_command("/старт").unwrap().0, "/start");
        assert_eq!(parse_command("/настройки").unwrap().0, "/settings");
    }

    fn cb_data(v: &Value) -> Vec<String> {
        v["inline_keyboard"].as_array().unwrap().iter().flat_map(|r| r.as_array().unwrap().iter().map(|b| b["callback_data"].as_str().unwrap().to_string())).collect()
    }

    #[test]
    fn home_button_sends_settings_callback_and_has_no_reply_keyboard() {
        let (_, kb) = home();
        assert_eq!(cb_data(&kb), vec!["settings"]);
        assert!(kb.get("keyboard").is_none() && kb.get("resize_keyboard").is_none());
    }

    #[test]
    fn settings_menu_has_three_sections_and_back() {
        let (t, kb) = menu();
        assert!(t.contains("Настройки"));
        assert_eq!(cb_data(&kb), vec!["m:p", "m:b", "mem", "home"]);
    }

    #[test]
    fn link_screen_contains_code_and_back() {
        let (t, kb) = link_screen("123456");
        assert!(t.contains("123456"));
        assert!(cb_data(&kb).contains(&"home".to_string()));
    }

    #[test]
    fn plain_text_is_not_a_command() {
        assert!(parse_command("привет /start").is_none());
        assert!(parse_command("").is_none());
    }

    #[test]
    fn value_is_integer_0_to_100() {
        assert_eq!(parse_value("18"), Some(18));
        assert_eq!(parse_value(" 100% "), Some(100));
        for bad in ["101", "-1", "abc", "5.5", ""] { assert_eq!(parse_value(bad), None); }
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
