-- v6.5.1: любые значения 0–100 (раньше только кратные 5)
alter table public.bot_settings drop constraint if exists bot_settings_formality_check;
alter table public.bot_settings add constraint bot_settings_formality_check check (formality between 0 and 100);
alter table public.bot_settings drop constraint if exists bot_settings_responsiveness_check;
alter table public.bot_settings add constraint bot_settings_responsiveness_check check (responsiveness between 0 and 100);
alter table public.bot_settings drop constraint if exists bot_settings_sincerity_check;
alter table public.bot_settings add constraint bot_settings_sincerity_check check (sincerity between 0 and 100);
alter table public.bot_settings drop constraint if exists bot_settings_artistry_check;
alter table public.bot_settings add constraint bot_settings_artistry_check check (artistry between 0 and 100);
