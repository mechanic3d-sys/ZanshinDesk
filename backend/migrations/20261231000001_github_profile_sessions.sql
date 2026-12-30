-- ZanshinDesk 0.7.0: provider profile and session sign-in source. Additive only.
-- IF NOT EXISTS: a column that is already present is kept together with its data.
ALTER TABLE auth_identities ADD COLUMN IF NOT EXISTS display_name TEXT;
ALTER TABLE auth_identities ADD COLUMN IF NOT EXISTS provider_login TEXT;
ALTER TABLE auth_identities ADD COLUMN IF NOT EXISTS avatar_url TEXT;
ALTER TABLE auth_oauth_flows ADD COLUMN IF NOT EXISTS result_login TEXT;
-- NULL for sessions issued before 0.7.0.
ALTER TABLE refresh_tokens ADD COLUMN IF NOT EXISTS auth_provider TEXT;
