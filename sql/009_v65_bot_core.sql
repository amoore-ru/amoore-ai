-- =====================================================================
-- amoore v6.5 «CORE» — бот: настройки тона (Persona Tuning), память, логи.
-- Supabase → SQL Editor → вставить целиком → Run. Идемпотентна, данные не удаляются.
-- Применять после 008.
-- =====================================================================

-- 1. bot_settings: по строке на (пользователь, режим). Режим: private (личка) или business (Telegram Business).
create table if not exists public.bot_settings (
  user_id          uuid not null references auth.users(id) on delete cascade,
  mode             text not null check (mode in ('private', 'business')),
  formality        smallint not null default 50 check (formality between 0 and 100 and formality % 5 = 0),
  responsiveness   smallint not null default 50 check (responsiveness between 0 and 100 and responsiveness % 5 = 0),
  sincerity        smallint not null default 50 check (sincerity between 0 and 100 and sincerity % 5 = 0),
  artistry         smallint not null default 50 check (artistry between 0 and 100 and artistry % 5 = 0),
  company_name     text not null default '' check (char_length(company_name) <= 120),
  website_url      text not null default '' check (website_url = '' or website_url ~* '^https://[^[:space:]]{3,300}$'),
  working_hours    text not null default '' check (char_length(working_hours) <= 200),
  custom_instructions text not null default '' check (char_length(custom_instructions) <= 1000),
  created_at       timestamptz not null default now(),
  updated_at       timestamptz not null default now(),
  primary key (user_id, mode)
);
alter table public.bot_settings enable row level security;
revoke all on public.bot_settings from anon, authenticated;
grant select, insert, update, delete on public.bot_settings to authenticated;
grant all on public.bot_settings to service_role;
drop policy if exists bs_select on public.bot_settings;
drop policy if exists bs_insert on public.bot_settings;
drop policy if exists bs_update on public.bot_settings;
drop policy if exists bs_delete on public.bot_settings;
create policy bs_select on public.bot_settings for select to authenticated using (user_id = auth.uid());
create policy bs_insert on public.bot_settings for insert to authenticated with check (user_id = auth.uid() and public.is_active_user());
create policy bs_update on public.bot_settings for update to authenticated using (user_id = auth.uid()) with check (user_id = auth.uid());
create policy bs_delete on public.bot_settings for delete to authenticated using (user_id = auth.uid());
drop trigger if exists bs_touch on public.bot_settings;
create trigger bs_touch before update on public.bot_settings for each row execute function public.trg_touch_updated_at();

-- 2. bot_prefs: общие переключатели (запоминание).
create table if not exists public.bot_prefs (
  user_id         uuid primary key references auth.users(id) on delete cascade,
  memory_enabled  boolean not null default true,
  updated_at      timestamptz not null default now()
);
alter table public.bot_prefs enable row level security;
revoke all on public.bot_prefs from anon, authenticated;
grant select, insert, update on public.bot_prefs to authenticated;
grant all on public.bot_prefs to service_role;
drop policy if exists bp_select on public.bot_prefs;
drop policy if exists bp_insert on public.bot_prefs;
drop policy if exists bp_update on public.bot_prefs;
create policy bp_select on public.bot_prefs for select to authenticated using (user_id = auth.uid());
create policy bp_insert on public.bot_prefs for insert to authenticated with check (user_id = auth.uid() and public.is_active_user());
create policy bp_update on public.bot_prefs for update to authenticated using (user_id = auth.uid()) with check (user_id = auth.uid());
drop trigger if exists bp_touch on public.bot_prefs;
create trigger bp_touch before update on public.bot_prefs for each row execute function public.trg_touch_updated_at();

-- 3. user_memory: долгосрочные факты. Пользователь видит и удаляет свои; пишет только бот (service_role).
create table if not exists public.user_memory (
  id          uuid primary key default gen_random_uuid(),
  user_id     uuid not null references auth.users(id) on delete cascade,
  fact        text not null check (char_length(fact) between 3 and 300),
  fact_key    text generated always as (lower(btrim(fact))) stored,
  created_at  timestamptz not null default now(),
  unique (user_id, fact_key)
);
create index if not exists user_memory_user_idx on public.user_memory (user_id, created_at desc);
alter table public.user_memory enable row level security;
revoke all on public.user_memory from anon, authenticated;
grant select, delete on public.user_memory to authenticated;
grant all on public.user_memory to service_role;
drop policy if exists um_select on public.user_memory;
drop policy if exists um_delete on public.user_memory;
create policy um_select on public.user_memory for select to authenticated using (user_id = auth.uid());
create policy um_delete on public.user_memory for delete to authenticated using (user_id = auth.uid());

-- лимит: не более 50 фактов на человека (старые вытесняются)
create or replace function public.trg_user_memory_cap() returns trigger language plpgsql set search_path = public as $$
begin
  delete from public.user_memory where id in (
    select id from public.user_memory where user_id = new.user_id order by created_at desc offset 49
  );
  return new;
end $$;
drop trigger if exists um_cap on public.user_memory;
create trigger um_cap after insert on public.user_memory for each row execute function public.trg_user_memory_cap();

-- 4. bot_logs: только для бота и админов (клиентам закрыто полностью).
create table if not exists public.bot_logs (
  id          bigint generated always as identity primary key,
  level       text not null default 'error' check (level in ('info', 'warn', 'error')),
  reason      text not null check (char_length(reason) <= 80),
  details     text not null default '' check (char_length(details) <= 2000),
  created_at  timestamptz not null default now()
);
create index if not exists bot_logs_created_idx on public.bot_logs (created_at desc);
alter table public.bot_logs enable row level security;
revoke all on public.bot_logs from anon, authenticated;
grant all on public.bot_logs to service_role;

-- 5. business_clients: «клиент уже писал» определяется по БД, а не по RAM (переживает перезапуск Render). Только бот.
create table if not exists public.business_clients (
  owner_tg        bigint not null,
  client_chat_id  bigint not null,
  first_seen      timestamptz not null default now(),
  primary key (owner_tg, client_chat_id)
);
alter table public.business_clients enable row level security;
revoke all on public.business_clients from anon, authenticated;
grant all on public.business_clients to service_role;
