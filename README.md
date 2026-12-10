# amoore-ai-rust — Telegram-бот amoore (Rust), v6.5.1 «CORE»

Вебхук-бот: `POST /webhook` (проверка `X-Telegram-Bot-Api-Secret-Token`), `GET /health`, `GET /`.

## Что умеет
* **Ни одной готовой фразы.** Любой текст (личка, группа, Telegram Business, распознанный голос) пишет ИИ. Команды только `/start` и `/settings`.
* **Провайдеры ИИ:** Groq (`openai/gpt-oss-120b` → `-20b`) → OpenRouter → Gemini; ключи по очереди, паузы при 429, backoff. Если упали все — пользователь не получает ничего, ошибка уходит владельцу (`OWNER_ID`) не чаще раза в 15 минут на одну причину (+ запись в `bot_logs`).
* **Persona Tuning** (`persona.rs` + `persona.json`): 4 ползунка (официальность, отзывчивость, искренность, художественность; диапазоны 0–33 / 34–66 / 67–100) читаются из `bot_settings` (кэш 60 с). Отдельно для личных сообщений и Business. Поля санитизируются от prompt injection.
* **Telegram Business:** `business_connection` / `business_message`, ответ через `business_connection_id`. Название компании, сайт (только https), часы работы и инструкция подставляются в промпт. Приветствие первому сообщению клиента генерирует ИИ; «первое» определяется по таблице `business_clients`, а не по RAM.
* **Голосовые:** скачивание файла → Groq Whisper (`whisper-large-v3-turbo`) → как обычный текст. Лимит: 120 с и 5 МБ.
* **Память:** 20 последних сообщений в RAM (забываются через 6 ч простоя) + выжимка вытесненной части; факты о человеке раз в 4 реплики в `user_memory` (до 50, дубли отбрасываются). Человек видит и удаляет факты в профиле amoore id, может отключить запоминание (`bot_prefs`).
* **/settings:** панель inline-кнопок (тон и режим). Если Telegram не привязан к amoore id, бот выдаёт 6-значный код привязки (15 минут).
* **Inline-режим** (`@имя_бота запрос`), в группах — только `@упоминание` или ответ боту, выключение через `bot_status.is_online`, heartbeat раз в 5 минут.

## Переменные окружения
| Имя | Обязательно | Что это |
|---|---|---|
| `TELEGRAM_BOT_TOKEN` | да | токен от @BotFather |
| `WEBHOOK_SECRET` | да | секрет вебхука (тот же в `setWebhook`) |
| `GROQ_API_KEY` | да* | ключ Groq (+ `GROQ_API_KEY_1…_9`); нужен и для голосовых |
| `OPENROUTER_API_KEY` | нет | запасной провайдер (+ `_1…_9`, `OPENROUTER_MODEL`) |
| `GEMINI_API_KEY` | нет | запасной провайдер (+ `_1…_9`, `GEMINI_MODEL`) |
| `SUPABASE_URL` | да | `https://<ref>.supabase.co` (без `/rest/v1`) |
| `SUPABASE_SERVICE_ROLE_KEY` | да | service_role-ключ; только в боте, никогда в браузере |
| `OWNER_ID` | желательно | Telegram id владельца: получает ошибки |
| `PORT`, `RUST_LOG` | нет | Render задаёт порт сам |

\* достаточно одного любого провайдера, но без Groq не работают голосовые.

## База данных
Выполните `sql/009_v65_bot_core.sql` (идемпотентна, после 001–008): `bot_settings`, `bot_prefs`, `user_memory`, `bot_logs`, `business_clients` с RLS.

## Telegram Business
В Telegram (нужен Premium): Настройки → Telegram для бизнеса → Чат-боты → выберите бота. `setWebhook` должен включать `allowed_updates`: `message`, `callback_query`, `inline_query`, `business_connection`, `business_message`.

## Проверка
```bash
cargo test   # юнит-тесты, сеть не нужна
cargo run
```
`Cargo.lock` создаёт GitHub Actions: Actions → «Cargo.lock» → Run workflow (там же `cargo test`).
