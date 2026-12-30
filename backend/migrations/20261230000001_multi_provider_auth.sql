-- ZanshinDesk 0.6.0: Multi-Provider Authentication
--
-- This migration is additive and keeps every 0.5.0 user, computer, host credential,
-- pairing code and active refresh session intact. Existing Google users are copied
-- into auth_identities; their user_id (and therefore all owned rows) never changes.
-- Accounts are never merged by email: provider + provider_subject is the only key.

-- Non-Google users have no legacy Google subject. NULLs are allowed by the existing
-- UNIQUE constraint, so multiple non-Google users can coexist.
ALTER TABLE users ALTER COLUMN google_sub DROP NOT NULL;

CREATE TABLE auth_identities (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider TEXT NOT NULL CHECK (provider IN ('google', 'yandex', 'github', 'email')),
    provider_subject TEXT NOT NULL,
    provider_email TEXT,
    email_verified BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- The external identity is globally unique per provider.
    UNIQUE (provider, provider_subject),
    -- A ZanshinDesk account has at most one identity of each provider.
    UNIQUE (user_id, provider)
);

CREATE INDEX idx_auth_identities_user ON auth_identities (user_id);
CREATE INDEX idx_auth_identities_email
    ON auth_identities (provider, provider_email)
    WHERE provider_email IS NOT NULL;

-- Migrate every 0.5.0 Google account. 0.5.0 verified email_verified=true before
-- creating an account, so legacy Google identities are marked verified.
-- md5() is built into PostgreSQL; no extension is required.
INSERT INTO auth_identities (
    id, user_id, provider, provider_subject, provider_email, email_verified, created_at, updated_at
)
SELECT
    md5('google:' || google_sub)::uuid,
    id,
    'google',
    google_sub,
    email,
    TRUE,
    created_at,
    updated_at
FROM users
WHERE google_sub IS NOT NULL
ON CONFLICT (provider, provider_subject) DO NOTHING;

-- Server-side OAuth 2.0 Authorization Code + PKCE flows (login and account linking).
-- Only SHA-256 hashes of the state and one-time exchange ticket are stored.
CREATE TABLE auth_oauth_flows (
    id UUID PRIMARY KEY,
    provider TEXT NOT NULL CHECK (provider IN ('yandex', 'github')),
    mode TEXT NOT NULL CHECK (mode IN ('login', 'link')),
    state_hash TEXT NOT NULL UNIQUE,
    code_verifier TEXT NOT NULL,
    redirect_uri TEXT NOT NULL,
    -- Optional SHA-256 of a client-generated nonce that binds the returned ticket
    -- to the app instance that started the flow (extra login-CSRF protection).
    client_nonce_hash TEXT,
    link_user_id UUID REFERENCES users(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    consumed_at TIMESTAMPTZ,
    exchange_ticket_hash TEXT UNIQUE,
    exchange_ticket_expires_at TIMESTAMPTZ,
    ticket_consumed_at TIMESTAMPTZ,
    result_user_id UUID REFERENCES users(id) ON DELETE CASCADE,
    result_provider_subject TEXT,
    result_provider_email TEXT,
    result_email_verified BOOLEAN,
    result_name TEXT,
    result_picture_url TEXT,
    CONSTRAINT auth_oauth_flows_mode_owner CHECK (
        (mode = 'login' AND link_user_id IS NULL)
        OR (mode = 'link' AND link_user_id IS NOT NULL)
    )
);

CREATE INDEX idx_auth_oauth_flows_expires ON auth_oauth_flows (expires_at);
CREATE INDEX idx_auth_oauth_flows_link_user
    ON auth_oauth_flows (link_user_id)
    WHERE link_user_id IS NOT NULL;

-- One-time email login / email linking codes. Only a keyed HMAC of the code is
-- stored; attempts are counted on the server; consumed codes cannot be reused.
CREATE TABLE email_auth_challenges (
    id UUID PRIMARY KEY,
    email TEXT NOT NULL,
    purpose TEXT NOT NULL DEFAULT 'login' CHECK (purpose IN ('login', 'link')),
    user_id UUID REFERENCES users(id) ON DELETE CASCADE,
    code_hash TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL CHECK (max_attempts >= 1),
    consumed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT email_auth_challenges_purpose_owner CHECK (
        (purpose = 'login' AND user_id IS NULL)
        OR (purpose = 'link' AND user_id IS NOT NULL)
    )
);

CREATE INDEX idx_email_auth_challenges_lookup
    ON email_auth_challenges (email, purpose, created_at DESC);
CREATE INDEX idx_email_auth_challenges_user
    ON email_auth_challenges (user_id, created_at DESC)
    WHERE user_id IS NOT NULL;
