//! POST /api/v1/chat — чат приложения: тот же промпт, роутинг и память, что в Telegram.
use std::{collections::HashMap, convert::Infallible, sync::{Arc, Mutex, OnceLock}, time::{Duration, Instant}};
use axum::{extract::State, http::{header, HeaderMap, StatusCode}, response::{sse::{Event, Sse}, IntoResponse, Response}, Json};
use serde_json::{json, Value};
use crate::ai_logic::ChatMessage;
use crate::persona::{build_system_prompt, Mode, Persona};
use crate::tg_handlers::{after_reply, AppState};

const CORS: [(header::HeaderName, &str); 3] = [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"), (header::ACCESS_CONTROL_ALLOW_HEADERS, "authorization, content-type"), (header::ACCESS_CONTROL_ALLOW_METHODS, "POST, OPTIONS")];

pub async fn preflight() -> impl IntoResponse { (StatusCode::NO_CONTENT, CORS) }

fn allowed(uid: &str) -> bool {
    static HITS: OnceLock<Mutex<HashMap<String, Vec<Instant>>>> = OnceLock::new();
    let mut map = HITS.get_or_init(Default::default).lock().unwrap();
    let v = map.entry(uid.to_string()).or_default();
    v.retain(|t| t.elapsed() < Duration::from_secs(60));
    if v.len() >= 20 { return false; }
    v.push(Instant::now());
    true
}

pub async fn chat(State(st): State<Arc<AppState>>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let fail = |code: StatusCode| (code, CORS).into_response();
    let token = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    let Some(uid) = (match token { Some(t) => st.db.user_of_token(t).await, None => None }) else { return fail(StatusCode::UNAUTHORIZED) };
    let text = body["message"].as_str().unwrap_or("").trim();
    if text.is_empty() || text.chars().count() > 4000 { return fail(StatusCode::BAD_REQUEST) }
    if !allowed(&uid) { return fail(StatusCode::TOO_MANY_REQUESTS) }
    let persona = st.db.bot_settings(&uid, "private").await.map(|r| Persona::from_row(&r)).unwrap_or_default();
    let facts = if st.db.memory_enabled(&uid).await { st.db.facts(&uid).await } else { Vec::new() };
    // ключ памяти: Telegram ID, если привязан (общая история), иначе отрицательное число из uuid
    let key = st.db.telegram_of(&uid).await.unwrap_or_else(|| -(i64::from_str_radix(&uid.replace('-', "")[..15], 16).unwrap_or(1)));
    if st.ai.history().get(key).is_empty() {
        st.ai.history().restore(key, st.db.recent_chat(&uid).await);
        if st.db.memory_enabled(&uid).await {
            if let Some(s) = st.db.load_summary(key).await {
                st.ai.history().set_summary(key, s);
            }
        }
    }
    let sys = build_system_prompt(Mode::Private, &persona, "", &facts, &st.ai.history().summary(key)) + crate::ai_logic::answer_rules() + &st.db.news_block().await;
    let mut msgs = vec![ChatMessage::new("system", &sys)];
    msgs.extend(st.ai.history().get(key));
    msgs.push(ChatMessage::new("user", text));
    let (tx, rx) = tokio::sync::mpsc::channel::<Option<String>>(8);
    let question = text.to_string();
    tokio::spawn(async move {
        match st.ai.chat_stream(&msgs, &tx).await {
            Ok((mut answer, done)) if !answer.is_empty() => {
                let dropped = st.ai.history().push_pair(key, &question, &answer);
                if !done { answer.push_str(" (остановлено)"); }
                st.db.save_exchange(&uid, "app", &question, &answer).await;
                after_reply(st.clone(), key, Some(uid), dropped).await;
            }
            Ok(_) => {}
            Err(e) => st.alert_owner("ИИ недоступен (приложение)", &e.to_string()).await,
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|d| {
            let data = match d { Some(t) => json!({ "t": t }).to_string(), None => "[DONE]".to_string() };
            (Ok::<_, Infallible>(Event::default().data(data)), rx)
        })
    });
    (CORS, [("cache-control", "no-cache"), ("x-accel-buffering", "no")], Sse::new(stream)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rate_limit_is_20_per_minute() {
        assert!((0..20).all(|_| allowed("u-test")));
        assert!(!allowed("u-test"));
    }
}
