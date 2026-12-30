-- ZanshinDesk 0.7.0: provider profile and session sign-in source. Additive only.
ALTER TABLE auth_identities ADD COLUMN display_name TEXT;
ALTER TABLE auth_identities ADD COLUMN provider_login TEXT;
ALTER TABLE auth_identities ADD COLUMN avatar_url TEXT;
ALTER TABLE auth_oauth_flows ADD COLUMN result_login TEXT;
-- NULL for sessions issued before 0.7.0.
ALTER TABLE refresh_tokens ADD COLUMN auth_provider TEXT;
