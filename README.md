# amoore-ai-rust

Telegram-бот amoore: диалог с ИИ-собеседником, настройка характера, режим Telegram Business, память диалога. Работает как webhook-сервис.

## Стек

Rust 1.88, Axum, Tokio, Reqwest. База данных и аутентификация — Supabase (REST). Провайдеры ИИ: Groq (основной), OpenRouter и Gemini (резервные). Сборка — Docker (`Dockerfile`), хостинг — Render.

## Эндпоинты

| Метод и путь | Назначение |
|---|---|
| `POST /webhook` | Приём обновлений Telegram; проверяется заголовок `X-Telegram-Bot-Api-Secret-Token` |
| `GET /health` | Проверка состояния для Render |
| `GET /` | Служебный ответ |

## Переменные окружения

| Имя | Обязательна | Описание |
|---|---|---|
| `TELEGRAM_BOT_TOKEN` | да | Токен бота от @BotFather |
| `WEBHOOK_SECRET` | да | Секрет вебхука: латиница, цифры, `_`, `-`; до 256 символов |
| `GROQ_API_KEY` | да | Ключ Groq; резервные: `GROQ_API_KEY_1` … `GROQ_API_KEY_9` |
| `SUPABASE_URL` | да | `https://<ref>.supabase.co`, без `/rest/v1` |
| `SUPABASE_SERVICE_ROLE_KEY` | да | Ключ `service_role` проекта Supabase |
| `OWNER_ID` | рекомендуется | Telegram ID владельца: отвечает всегда, в том числе при выключенном боте |
| `OPENROUTER_API_KEY` | нет | Резервный провайдер; дополнительные ключи `_1` … `_9`; модель — `OPENROUTER_MODEL` |
| `GEMINI_API_KEY` | нет | Второй резервный провайдер; модель — `GEMINI_MODEL` |
| `PORT` | нет | Задаётся Render автоматически |
| `RUST_LOG` | нет | Уровень журнала, по умолчанию `info` |

Шаблон переменных — `.env.example`. Файл `.env` в репозиторий не добавляется.

## Деплой (Render)

1. Содержимое этой папки размещается в корне отдельного репозитория GitHub.
2. Render → New → Blueprint → выбрать репозиторий. Параметры сервиса считываются из `render.yaml` (Docker, health check `/health`).
3. Задать значения переменных окружения из таблицы выше. Применить схему базы данных: `sql/DATABASE_FULL_SCHEMA.sql` основного проекта.
4. После статуса Live зарегистрировать вебхук (один раз):

```
https://api.telegram.org/bot<TELEGRAM_BOT_TOKEN>/setWebhook?url=https://<сервис>.onrender.com/webhook&secret_token=<WEBHOOK_SECRET>
```

5. Проверка: `https://<сервис>.onrender.com/health` возвращает `{"status":"ok"}`; `getWebhookInfo` не содержит `last_error_message`.

## Фиксация зависимостей

Файл `Cargo.lock` создаётся командой `cargo generate-lockfile` либо workflow GitHub Actions `Cargo.lock` (Actions → Cargo.lock → Run workflow) и коммитится в репозиторий.

## Локальный запуск

```bash
cp .env.example .env   # заполнить значения
cargo test
cargo run --release
```
