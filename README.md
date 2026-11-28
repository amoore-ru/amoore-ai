# amoore-ai-rust — Telegram-бот amoore (Rust)

Вебхук-бот: `POST /webhook` (проверка `X-Telegram-Bot-Api-Secret-Token`), `GET /health`, `GET /`.

## Что умеет
* `/start` — приветствие.
* Любой другой текст → ИИ (Groq, модели `openai/gpt-oss-120b` → `openai/gpt-oss-20b`), ответ от лица amoore.
* Память: последние 20 сообщений на чат в оперативной памяти (после перезапуска сбрасывается; постоянная память — позже).
* Если в Supabase `bot_status.is_online = false` — ответ тоже пишет ИИ («создатель меня выключил, скоро вернусь»). Основатель (`OWNER_ID`) проходит всегда.
* В группах отвечает только на `@упоминание` или ответ на своё сообщение.
* Heartbeat раз в 5 минут в `bot_status.last_heartbeat`, регистрация подписчиков в `bot_subscribers`.

## Переменные окружения
| Имя | Обязательно | Что это |
|---|---|---|
| `TELEGRAM_BOT_TOKEN` | да | токен от @BotFather |
| `WEBHOOK_SECRET` | да | секрет вебхука (тот же в `setWebhook`) |
| `GROQ_API_KEY` | да | ключ Groq; запасные — `GROQ_API_KEY_1` … `_9` |
| `SUPABASE_URL` | да | `https://<ref>.supabase.co` (без `/rest/v1`) |
| `SUPABASE_SERVICE_ROLE_KEY` | да | service_role-ключ того же проекта |
| `OWNER_ID` | желательно | Telegram id Основателя |
| `PORT` | нет | Render задаёт сам (по умолчанию 10000) |
| `RUST_LOG` | нет | `info` по умолчанию |

## Локально
```bash
cp .env.example .env   # заполнить, затем экспортировать переменные
cargo test             # юнит-тесты, сеть не нужна
cargo run
```
`Cargo.lock` создаётся при первой сборке; закоммитьте его в репозиторий, чтобы версии зависимостей были зафиксированы.
Деплой на Render — см. `DEPLOY_GUIDE.md` в архиве.
