use std::time::Duration as StdDuration;

use anyhow::Context;
use chrono::{DateTime, Utc};
use sqlx::postgres::{PgPoolOptions, PgRow};
use sqlx::{FromRow, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::config::Config;
use crate::oauth::OAuthProfile;

#[derive(Debug, Clone, FromRow)]
pub struct UserRow {
    pub id: Uuid,
    /// Legacy 0.5.0 column; NULL for non-Google accounts. `auth_identities` is
    /// the source of truth for every sign-in method since 0.6.0.
    pub google_sub: Option<String>,
    pub email: String,
    pub name: String,
    pub picture_url: Option<String>,
    /// Public GitHub login (never a token); NULL for non-GitHub accounts.
    pub github_login: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuthIdentityRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub provider: String,
    pub provider_subject: String,
    pub provider_email: Option<String>,
    pub email_verified: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug)]
pub enum LinkIdentityOutcome {
    Linked(AuthIdentityRow),
    AlreadyLinked(AuthIdentityRow),
    BelongsOtherAccount,
    ProviderAlreadyLinked,
}

#[derive(Debug)]
pub enum DeleteIdentityOutcome {
    Deleted { provider: String, subject: String },
    NotFound,
    LastMethod,
}

#[derive(Debug, Clone, FromRow)]
pub struct ConsumedOAuthFlow {
    pub id: Uuid,
    pub provider: String,
    pub mode: String,
    pub code_verifier: String,
    pub redirect_uri: String,
    pub link_user_id: Option<Uuid>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
struct LinkableOAuthFlow {
    id: Uuid,
    provider: String,
    result_provider_subject: Option<String>,
    result_provider_email: Option<String>,
    result_email_verified: Option<bool>,
    result_provider_login: Option<String>,
    result_name: Option<String>,
    result_picture_url: Option<String>,
}

/// Result of consuming a one-time OAuth login ticket. The provider is the one
/// that actually authenticated this session (used for `authProvider` in the client).
#[derive(Debug, Clone, FromRow)]
pub struct LoginTicket {
    pub user_id: Uuid,
    pub provider: String,
}

#[derive(Debug)]
pub enum LinkTicketOutcome {
    Linked(AuthIdentityRow),
    AlreadyLinked(AuthIdentityRow),
    BelongsOtherAccount,
    ProviderAlreadyLinked,
    InvalidTicket,
}

#[derive(Debug, Clone)]
pub enum EmailVerifyOutcome {
    Verified,
    InvalidCode { attempts_remaining: i64 },
    Expired,
    Used,
    TooManyAttempts,
    NotFound,
}

const USER_COLUMNS: &str =
    "id, google_sub, email, name, picture_url, github_login, created_at, updated_at";
const IDENTITY_COLUMNS: &str =
    "id, user_id, provider, provider_subject, provider_email, email_verified, created_at, updated_at";

#[derive(Debug, Clone, FromRow)]
pub struct ComputerRow {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub name: String,
    pub hostname: String,
    pub platform: String,
    pub is_online: bool,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub last_connected_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PairingCodeRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub expires_at: DateTime<Utc>,
    pub used_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct HostCredentialRow {
    pub credential_id: Uuid,
    pub computer_id: Uuid,
    pub owner_id: Uuid,
}

#[derive(Debug, Clone)]
pub struct HostHeartbeatOutcome {
    pub computer: ComputerRow,
    pub became_online: bool,
}

#[derive(Debug)]
pub enum RotateOutcome {
    Rotated {
        user_id: Uuid,
        family_id: Uuid,
        auth_provider: Option<String>,
    },
    Invalid,
    Replayed,
    Expired,
}

#[derive(Debug)]
pub enum RegisterHostOutcome {
    Registered {
        computer: ComputerRow,
        host_id: Uuid,
    },
    NotFound,
    Used,
    Expired,
    DeviceLimit,
}

const COMPUTER_COLUMNS: &str = "id, owner_id, name, hostname, platform, is_online, \
     last_seen_at, last_connected_at, created_at";

pub async fn connect_and_migrate(config: &Config) -> anyhow::Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(config.database_max_connections)
        .acquire_timeout(StdDuration::from_secs(10))
        .connect(&config.database_url)
        .await
        .context("не удалось подключиться к PostgreSQL (проверьте DATABASE_URL)")?;

    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .context("не удалось применить миграции базы данных")?;

    Ok(pool)
}

// ---------------------------------------------------------------------------
// Users, identities and sessions
// ---------------------------------------------------------------------------

async fn get_user_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<Option<UserRow>, sqlx::Error> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE id = $1");
    sqlx::query_as::<_, UserRow>(&sql)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
}

async fn get_user_by_identity(
    tx: &mut Transaction<'_, Postgres>,
    identity: &AuthIdentityRow,
) -> Result<UserRow, sqlx::Error> {
    get_user_tx(tx, identity.user_id)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
}

/// Resolves a provider identity to a ZanshinDesk account, creating a new account
/// only when this exact `(provider, provider_subject)` was never seen before.
///
/// Deliberately does NOT search by email: a GitHub/Yandex/email login with the same
/// email as an existing account creates a separate account until the owner links
/// the methods explicitly from an authenticated session.
pub async fn login_or_register_oauth(
    pool: &PgPool,
    provider: &str,
    profile: &OAuthProfile,
) -> Result<UserRow, sqlx::Error> {
    let mut tx = pool.begin().await?;

    let existing = sqlx::query_as::<_, AuthIdentityRow>(&format!(
        "SELECT {IDENTITY_COLUMNS} FROM auth_identities
         WHERE provider = $1 AND provider_subject = $2 FOR UPDATE"
    ))
    .bind(provider)
    .bind(&profile.subject)
    .fetch_optional(&mut *tx)
    .await?;

    if let Some(identity) = existing {
        let sql = format!(
            "UPDATE auth_identities
             SET provider_email = CASE
                     WHEN $2::text IS NOT NULL AND ($3 OR provider_email IS NULL) THEN $2
                     ELSE provider_email
                 END,
                 email_verified = CASE
                     WHEN $2::text IS NOT NULL AND ($3 OR provider_email IS NULL) THEN $3
                     ELSE email_verified
                 END,
                 updated_at = now()
             WHERE id = $1
             RETURNING {IDENTITY_COLUMNS}"
        );
        let identity = sqlx::query_as::<_, AuthIdentityRow>(&sql)
            .bind(identity.id)
            .bind(profile.email.as_deref())
            .bind(profile.email_verified)
            .fetch_one(&mut *tx)
            .await?;
        // Refresh the stored public profile from the provider. This keeps the
        // GitHub display name, username and avatar URL current on every login
        // without any extra OAuth flow in the Android app.
        let update_user = format!(
            "UPDATE users
             SET github_login = CASE WHEN $2 = 'github' THEN COALESCE($3, github_login) ELSE github_login END,
                 name = COALESCE($4, name),
                 picture_url = COALESCE($5, picture_url),
                 updated_at = now()
             WHERE id = $1
             RETURNING {USER_COLUMNS}"
        );
        let user = sqlx::query_as::<_, UserRow>(&update_user)
            .bind(identity.user_id)
            .bind(provider)
            .bind(if provider == "github" {
                profile.username.as_deref()
            } else {
                None
            })
            .bind(profile.name.as_deref())
            .bind(profile.picture_url.as_deref())
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(user);
    }

    let user_id = Uuid::new_v4();
    let email = profile.email.clone().unwrap_or_default();
    let name = profile
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| default_name(&email));
    let google_sub = (provider == "google").then_some(profile.subject.as_str());
    let github_login = if provider == "github" {
        profile.username.as_deref()
    } else {
        None
    };

    let insert_user = format!(
        "INSERT INTO users (id, google_sub, email, name, picture_url, github_login)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING {USER_COLUMNS}"
    );
    let user = sqlx::query_as::<_, UserRow>(&insert_user)
        .bind(user_id)
        .bind(google_sub)
        .bind(&email)
        .bind(&name)
        .bind(profile.picture_url.as_deref())
        .bind(github_login)
        .fetch_one(&mut *tx)
        .await?;

    let insert_identity = format!(
        "INSERT INTO auth_identities
             (id, user_id, provider, provider_subject, provider_email, email_verified)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (provider, provider_subject) DO NOTHING
         RETURNING {IDENTITY_COLUMNS}"
    );
    let inserted = sqlx::query_as::<_, AuthIdentityRow>(&insert_identity)
        .bind(Uuid::new_v4())
        .bind(user_id)
        .bind(provider)
        .bind(&profile.subject)
        .bind(profile.email.as_deref())
        .bind(profile.email_verified && profile.email.is_some())
        .fetch_optional(&mut *tx)
        .await?;

    if inserted.is_some() {
        tx.commit().await?;
        return Ok(user);
    }

    // A concurrent login created the same identity first. Use that account and let
    // this transaction (including the just-created orphan user) roll back.
    tx.rollback().await?;
    let mut tx = pool.begin().await?;
    let identity = sqlx::query_as::<_, AuthIdentityRow>(&format!(
        "SELECT {IDENTITY_COLUMNS} FROM auth_identities
         WHERE provider = $1 AND provider_subject = $2 FOR UPDATE"
    ))
    .bind(provider)
    .bind(&profile.subject)
    .fetch_one(&mut *tx)
    .await?;
    let user = get_user_by_identity(&mut tx, &identity).await?;
    tx.commit().await?;
    Ok(user)
}

/// Verified email login: `provider_subject` is the normalized email address.
pub async fn login_or_register_email(pool: &PgPool, email: &str) -> Result<UserRow, sqlx::Error> {
    let profile = OAuthProfile {
        subject: email.to_string(),
        email: Some(email.to_string()),
        email_verified: true,
        name: None,
        picture_url: None,
        username: None,
    };
    login_or_register_oauth(pool, "email", &profile).await
}

fn default_name(email: &str) -> String {
    email
        .split('@')
        .next()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Пользователь")
        .to_string()
}

pub async fn get_user(pool: &PgPool, id: Uuid) -> Result<Option<UserRow>, sqlx::Error> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE id = $1");
    sqlx::query_as::<_, UserRow>(&sql)
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn list_identities(
    pool: &PgPool,
    user_id: Uuid,
) -> Result<Vec<AuthIdentityRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {IDENTITY_COLUMNS} FROM auth_identities
         WHERE user_id = $1 ORDER BY created_at, provider"
    );
    sqlx::query_as::<_, AuthIdentityRow>(&sql)
        .bind(user_id)
        .fetch_all(pool)
        .await
}

async fn find_identity_tx(
    tx: &mut Transaction<'_, Postgres>,
    provider: &str,
    subject: &str,
) -> Result<Option<AuthIdentityRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {IDENTITY_COLUMNS} FROM auth_identities
         WHERE provider = $1 AND provider_subject = $2 FOR UPDATE"
    );
    sqlx::query_as::<_, AuthIdentityRow>(&sql)
        .bind(provider)
        .bind(subject)
        .fetch_optional(&mut **tx)
        .await
}

async fn find_user_provider_identity_tx(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    provider: &str,
) -> Result<Option<AuthIdentityRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {IDENTITY_COLUMNS} FROM auth_identities
         WHERE user_id = $1 AND provider = $2 FOR UPDATE"
    );
    sqlx::query_as::<_, AuthIdentityRow>(&sql)
        .bind(user_id)
        .bind(provider)
        .fetch_optional(&mut **tx)
        .await
}

async fn apply_linked_profile_tx(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    provider: &str,
    username: Option<&str>,
    display_name: Option<&str>,
    picture_url: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE users
         SET github_login = CASE WHEN $2 = 'github' THEN COALESCE($3, github_login) ELSE github_login END,
             name = CASE WHEN name = '' AND $4::text IS NOT NULL THEN $4 ELSE name END,
             picture_url = COALESCE(picture_url, $5),
             updated_at = now()
         WHERE id = $1",
    )
    .bind(user_id)
    .bind(provider)
    .bind(username)
    .bind(display_name)
    .bind(picture_url)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn link_identity_tx(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    provider: &str,
    subject: &str,
    email: Option<&str>,
    email_verified: bool,
    username: Option<&str>,
    display_name: Option<&str>,
    picture_url: Option<&str>,
) -> Result<LinkIdentityOutcome, sqlx::Error> {
    if let Some(existing) = find_identity_tx(tx, provider, subject).await? {
        return Ok(if existing.user_id == user_id {
            LinkIdentityOutcome::AlreadyLinked(existing)
        } else {
            LinkIdentityOutcome::BelongsOtherAccount
        });
    }
    if find_user_provider_identity_tx(tx, user_id, provider)
        .await?
        .is_some()
    {
        return Ok(LinkIdentityOutcome::ProviderAlreadyLinked);
    }

    let sql = format!(
        "INSERT INTO auth_identities
             (id, user_id, provider, provider_subject, provider_email, email_verified)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT DO NOTHING
         RETURNING {IDENTITY_COLUMNS}"
    );
    let inserted = sqlx::query_as::<_, AuthIdentityRow>(&sql)
        .bind(Uuid::new_v4())
        .bind(user_id)
        .bind(provider)
        .bind(subject)
        .bind(email)
        .bind(email_verified && email.is_some())
        .fetch_optional(&mut **tx)
        .await?;

    if let Some(identity) = inserted {
        if email_verified {
            sqlx::query(
                "UPDATE users SET email = $2, updated_at = now()
                 WHERE id = $1 AND email = ''",
            )
            .bind(user_id)
            .bind(email.unwrap_or_default())
            .execute(&mut **tx)
            .await?;
        }
        apply_linked_profile_tx(tx, user_id, provider, username, display_name, picture_url).await?;
        return Ok(LinkIdentityOutcome::Linked(identity));
    }

    // Lost a race with another transaction inserting the same identity.
    if let Some(existing) = find_identity_tx(tx, provider, subject).await? {
        return Ok(if existing.user_id == user_id {
            LinkIdentityOutcome::AlreadyLinked(existing)
        } else {
            LinkIdentityOutcome::BelongsOtherAccount
        });
    }
    Ok(LinkIdentityOutcome::ProviderAlreadyLinked)
}

/// Links a verified external identity to an account that is already authenticated.
/// Never moves an identity from another account and never merges accounts by email.
#[allow(clippy::too_many_arguments)]
pub async fn link_identity(
    pool: &PgPool,
    user_id: Uuid,
    provider: &str,
    subject: &str,
    email: Option<&str>,
    email_verified: bool,
    username: Option<&str>,
    display_name: Option<&str>,
    picture_url: Option<&str>,
) -> Result<LinkIdentityOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let outcome = link_identity_tx(
        &mut tx,
        user_id,
        provider,
        subject,
        email,
        email_verified,
        username,
        display_name,
        picture_url,
    )
    .await?;
    tx.commit().await?;
    Ok(outcome)
}

pub async fn delete_identity(
    pool: &PgPool,
    user_id: Uuid,
    provider: &str,
) -> Result<DeleteIdentityOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let rows = sqlx::query(
        "SELECT provider, provider_subject FROM auth_identities
         WHERE user_id = $1 FOR UPDATE",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;

    let Some(target) = rows
        .iter()
        .find(|row| row.get::<String, _>("provider") == provider)
    else {
        tx.rollback().await?;
        return Ok(DeleteIdentityOutcome::NotFound);
    };
    if rows.len() <= 1 {
        tx.rollback().await?;
        return Ok(DeleteIdentityOutcome::LastMethod);
    }
    let subject: String = target.get("provider_subject");

    sqlx::query("DELETE FROM auth_identities WHERE user_id = $1 AND provider = $2")
        .bind(user_id)
        .bind(provider)
        .execute(&mut *tx)
        .await?;

    if provider == "google" {
        // Release the legacy unique value so a future Google login for this
        // subject cannot collide with an account that no longer links Google.
        sqlx::query(
            "UPDATE users SET google_sub = NULL, updated_at = now()
             WHERE id = $1 AND google_sub = $2",
        )
        .bind(user_id)
        .bind(&subject)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(DeleteIdentityOutcome::Deleted {
        provider: provider.to_string(),
        subject,
    })
}

// ---------------------------------------------------------------------------
// OAuth authorization-code flows (state + PKCE + one-time exchange ticket)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub async fn create_oauth_flow(
    pool: &PgPool,
    id: Uuid,
    provider: &str,
    mode: &str,
    state_hash: &str,
    code_verifier: &str,
    redirect_uri: &str,
    client_nonce_hash: Option<&str>,
    link_user_id: Option<Uuid>,
    expires_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO auth_oauth_flows
             (id, provider, mode, state_hash, code_verifier, redirect_uri,
              client_nonce_hash, link_user_id, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(provider)
    .bind(mode)
    .bind(state_hash)
    .bind(code_verifier)
    .bind(redirect_uri)
    .bind(client_nonce_hash)
    .bind(link_user_id)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(())
}

/// Atomically consumes the state. A missing, expired, already used or wrong-provider
/// state returns `None`, which protects callbacks from CSRF and replay.
pub async fn consume_oauth_flow(
    pool: &PgPool,
    provider: &str,
    state_hash: &str,
    now: DateTime<Utc>,
) -> Result<Option<ConsumedOAuthFlow>, sqlx::Error> {
    sqlx::query_as::<_, ConsumedOAuthFlow>(
        "UPDATE auth_oauth_flows SET consumed_at = $3
         WHERE state_hash = $2 AND provider = $1
           AND consumed_at IS NULL AND expires_at > $3
         RETURNING id, provider, mode, code_verifier, redirect_uri, link_user_id, expires_at",
    )
    .bind(provider)
    .bind(state_hash)
    .bind(now)
    .fetch_optional(pool)
    .await
}

async fn set_exchange_ticket_tx(
    tx: &mut Transaction<'_, Postgres>,
    flow_id: Uuid,
    ticket_hash: &str,
    ticket_expires_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE auth_oauth_flows
         SET exchange_ticket_hash = $2, exchange_ticket_expires_at = $3
         WHERE id = $1",
    )
    .bind(flow_id)
    .bind(ticket_hash)
    .bind(ticket_expires_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Resolves (or creates) the account for a completed OAuth login and stores the
/// one-time exchange ticket on the flow.
pub async fn complete_oauth_login(
    pool: &PgPool,
    flow_id: Uuid,
    provider: &str,
    profile: &OAuthProfile,
    ticket_hash: &str,
    ticket_expires_at: DateTime<Utc>,
) -> Result<UserRow, sqlx::Error> {
    let user = login_or_register_oauth(pool, provider, profile).await?;
    let mut tx = pool.begin().await?;
    set_exchange_ticket_tx(&mut tx, flow_id, ticket_hash, ticket_expires_at).await?;
    sqlx::query("UPDATE auth_oauth_flows SET result_user_id = $2 WHERE id = $1")
        .bind(flow_id)
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(user)
}

/// Stores the provider-verified identity on a link flow. The identity is NOT linked
/// yet: the authenticated Android client must redeem the ticket and is re-checked
/// against `link_user_id`.
pub async fn complete_oauth_link_flow(
    pool: &PgPool,
    flow_id: Uuid,
    provider: &str,
    profile: &OAuthProfile,
    ticket_hash: &str,
    ticket_expires_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    debug_assert!(provider == "yandex" || provider == "github");
    sqlx::query(
        "UPDATE auth_oauth_flows
         SET exchange_ticket_hash = $2,
             exchange_ticket_expires_at = $3,
             result_provider_subject = $4,
             result_provider_email = $5,
             result_email_verified = $6,
             result_name = $7,
             result_picture_url = $8,
             result_provider_login = $9
         WHERE id = $1 AND mode = 'link'",
    )
    .bind(flow_id)
    .bind(ticket_hash)
    .bind(ticket_expires_at)
    .bind(&profile.subject)
    .bind(profile.email.as_deref())
    .bind(profile.email_verified && profile.email.is_some())
    .bind(profile.name.as_deref())
    .bind(profile.picture_url.as_deref())
    .bind(profile.username.as_deref())
    .execute(pool)
    .await?;
    Ok(())
}

/// Redeems a one-time login ticket. Returns the account id, or `None` when the
/// ticket is unknown, expired, already used, or belongs to a link flow.
pub async fn consume_login_ticket(
    pool: &PgPool,
    ticket_hash: &str,
    client_nonce_hash: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Option<LoginTicket>, sqlx::Error> {
    sqlx::query_as::<_, LoginTicket>(
        "UPDATE auth_oauth_flows SET ticket_consumed_at = $2
         WHERE exchange_ticket_hash = $1 AND mode = 'login'
           AND (client_nonce_hash IS NULL OR client_nonce_hash = $3)
           AND ticket_consumed_at IS NULL
           AND exchange_ticket_expires_at > $2
           AND result_user_id IS NOT NULL
         RETURNING result_user_id AS user_id, provider",
    )
    .bind(ticket_hash)
    .bind(now)
    .bind(client_nonce_hash)
    .fetch_optional(pool)
    .await
}

/// Redeems a link ticket for the authenticated user and links the stored identity
/// atomically. The flow's `link_user_id` must equal the current session's user id.
pub async fn complete_link_ticket(
    pool: &PgPool,
    user_id: Uuid,
    ticket_hash: &str,
    client_nonce_hash: Option<&str>,
    now: DateTime<Utc>,
) -> Result<LinkTicketOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let flow = sqlx::query_as::<_, LinkableOAuthFlow>(
        "SELECT id, provider, result_provider_subject, result_provider_email, result_email_verified,
                result_provider_login, result_name, result_picture_url
         FROM auth_oauth_flows
         WHERE exchange_ticket_hash = $1 AND mode = 'link' AND link_user_id = $2
           AND (client_nonce_hash IS NULL OR client_nonce_hash = $4)
           AND ticket_consumed_at IS NULL AND exchange_ticket_expires_at > $3
           AND result_provider_subject IS NOT NULL
         FOR UPDATE",
    )
    .bind(ticket_hash)
    .bind(user_id)
    .bind(now)
    .bind(client_nonce_hash)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(flow) = flow else {
        tx.rollback().await?;
        return Ok(LinkTicketOutcome::InvalidTicket);
    };
    let Some(subject) = flow.result_provider_subject.as_deref() else {
        tx.rollback().await?;
        return Ok(LinkTicketOutcome::InvalidTicket);
    };

    sqlx::query("UPDATE auth_oauth_flows SET ticket_consumed_at = $2 WHERE id = $1")
        .bind(flow.id)
        .bind(now)
        .execute(&mut *tx)
        .await?;

    let outcome = link_identity_tx(
        &mut tx,
        user_id,
        &flow.provider,
        subject,
        flow.result_provider_email.as_deref(),
        flow.result_email_verified.unwrap_or(false),
        flow.result_provider_login.as_deref(),
        flow.result_name.as_deref(),
        flow.result_picture_url.as_deref(),
    )
    .await?;
    if matches!(outcome, LinkIdentityOutcome::AlreadyLinked(_)) {
        apply_linked_profile_tx(
            &mut tx,
            user_id,
            &flow.provider,
            flow.result_provider_login.as_deref(),
            flow.result_name.as_deref(),
            flow.result_picture_url.as_deref(),
        )
        .await?;
    }
    tx.commit().await?;

    Ok(match outcome {
        LinkIdentityOutcome::Linked(identity) => LinkTicketOutcome::Linked(identity),
        LinkIdentityOutcome::AlreadyLinked(identity) => LinkTicketOutcome::AlreadyLinked(identity),
        LinkIdentityOutcome::BelongsOtherAccount => LinkTicketOutcome::BelongsOtherAccount,
        LinkIdentityOutcome::ProviderAlreadyLinked => LinkTicketOutcome::ProviderAlreadyLinked,
    })
}

// ---------------------------------------------------------------------------
// Email one-time codes
// ---------------------------------------------------------------------------

/// Returns when the most recent challenge for this email/purpose/owner was created.
/// Used for the resend cooldown; old challenges are not deleted, only expired.
pub async fn latest_email_challenge_created_at(
    pool: &PgPool,
    email: &str,
    purpose: &str,
    user_id: Option<Uuid>,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT created_at FROM email_auth_challenges
         WHERE email = $1 AND purpose = $2
           AND (($3::uuid IS NULL AND user_id IS NULL) OR user_id = $3)
         ORDER BY created_at DESC
         LIMIT 1",
    )
    .bind(email)
    .bind(purpose)
    .bind(user_id)
    .fetch_optional(pool)
    .await
}

/// Invalidates previous unused codes of the same email/purpose and stores a new one.
#[allow(clippy::too_many_arguments)]
pub async fn create_email_challenge(
    pool: &PgPool,
    id: Uuid,
    email: &str,
    purpose: &str,
    user_id: Option<Uuid>,
    code_hash: &str,
    expires_at: DateTime<Utc>,
    max_attempts: i64,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE email_auth_challenges SET expires_at = $3
         WHERE email = $1 AND purpose = $2
           AND (($4::uuid IS NULL AND user_id IS NULL) OR user_id = $4)
           AND consumed_at IS NULL AND expires_at > $3",
    )
    .bind(email)
    .bind(purpose)
    .bind(now)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO email_auth_challenges
             (id, email, purpose, user_id, code_hash, expires_at, max_attempts, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(email)
    .bind(purpose)
    .bind(user_id)
    .bind(code_hash)
    .bind(expires_at)
    .bind(max_attempts)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Marks a freshly created challenge unusable (for example when SMTP delivery failed),
/// so a code that never reached the user cannot be guessed later.
pub async fn expire_email_challenge(
    pool: &PgPool,
    id: Uuid,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE email_auth_challenges SET expires_at = $2 WHERE id = $1")
        .bind(id)
        .bind(now)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn find_identity_by_subject(
    pool: &PgPool,
    provider: &str,
    subject: &str,
) -> Result<Option<AuthIdentityRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {IDENTITY_COLUMNS} FROM auth_identities
         WHERE provider = $1 AND provider_subject = $2"
    );
    sqlx::query_as::<_, AuthIdentityRow>(&sql)
        .bind(provider)
        .bind(subject)
        .fetch_optional(pool)
        .await
}

pub async fn user_has_provider(
    pool: &PgPool,
    user_id: Uuid,
    provider: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM auth_identities WHERE user_id = $1 AND provider = $2
         )",
    )
    .bind(user_id)
    .bind(provider)
    .fetch_one(pool)
    .await
}

/// Atomically verifies and consumes the latest challenge for email/purpose/owner.
/// Wrong guesses increment `attempts` under a row lock; reaching `max_attempts`
/// locks the code even if the correct digits are supplied later.
pub async fn consume_email_challenge<F>(
    pool: &PgPool,
    email: &str,
    purpose: &str,
    user_id: Option<Uuid>,
    now: DateTime<Utc>,
    verify: F,
) -> Result<EmailVerifyOutcome, sqlx::Error>
where
    F: FnOnce(&str) -> bool,
{
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "SELECT id, code_hash, expires_at, attempts, max_attempts, consumed_at
         FROM email_auth_challenges
         WHERE email = $1 AND purpose = $2
           AND (($3::uuid IS NULL AND user_id IS NULL) OR user_id = $3)
         ORDER BY created_at DESC
         LIMIT 1
         FOR UPDATE",
    )
    .bind(email)
    .bind(purpose)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(row) = row else {
        tx.rollback().await?;
        return Ok(EmailVerifyOutcome::NotFound);
    };
    let id: Uuid = row.get("id");
    let code_hash: String = row.get("code_hash");
    let expires_at: DateTime<Utc> = row.get("expires_at");
    let attempts: i32 = row.get("attempts");
    let max_attempts: i32 = row.get("max_attempts");
    let consumed_at: Option<DateTime<Utc>> = row.get("consumed_at");

    if attempts >= max_attempts {
        tx.rollback().await?;
        return Ok(EmailVerifyOutcome::TooManyAttempts);
    }
    if consumed_at.is_some() {
        tx.rollback().await?;
        return Ok(EmailVerifyOutcome::Used);
    }
    if expires_at <= now {
        tx.rollback().await?;
        return Ok(EmailVerifyOutcome::Expired);
    }

    if verify(&code_hash) {
        sqlx::query("UPDATE email_auth_challenges SET consumed_at = $2 WHERE id = $1")
            .bind(id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(EmailVerifyOutcome::Verified);
    }

    let new_attempts = attempts + 1;
    sqlx::query("UPDATE email_auth_challenges SET attempts = $2 WHERE id = $1")
        .bind(id)
        .bind(new_attempts)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    if new_attempts >= max_attempts {
        Ok(EmailVerifyOutcome::TooManyAttempts)
    } else {
        Ok(EmailVerifyOutcome::InvalidCode {
            attempts_remaining: i64::from(max_attempts - new_attempts),
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn create_refresh_token(
    pool: &PgPool,
    id: Uuid,
    family_id: Uuid,
    user_id: Uuid,
    token_hash: &str,
    expires_at: DateTime<Utc>,
    auth_provider: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO refresh_tokens (id, family_id, user_id, token_hash, expires_at, auth_provider)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(family_id)
    .bind(user_id)
    .bind(token_hash)
    .bind(expires_at)
    .bind(auth_provider)
    .execute(pool)
    .await?;
    Ok(())
}

/// Rotates a refresh token inside a row-locked transaction. Reuse of an already
/// rotated/revoked token revokes the whole session family (replay detection).
pub async fn rotate_refresh_token(
    pool: &PgPool,
    old_token_hash: &str,
    new_token_id: Uuid,
    new_token_hash: &str,
    new_expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<RotateOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;

    let row = sqlx::query(
        "SELECT id, family_id, user_id, expires_at, revoked_at, auth_provider
         FROM refresh_tokens WHERE token_hash = $1 FOR UPDATE",
    )
    .bind(old_token_hash)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(row) = row else {
        tx.rollback().await?;
        return Ok(RotateOutcome::Invalid);
    };

    let token_id: Uuid = row.get("id");
    let family_id: Uuid = row.get("family_id");
    let user_id: Uuid = row.get("user_id");
    let expires_at: DateTime<Utc> = row.get("expires_at");
    let revoked_at: Option<DateTime<Utc>> = row.get("revoked_at");
    let stored_provider: Option<String> = row.get("auth_provider");
    // Sessions issued before 0.7.0 have no stored provider. Resolve it once here
    // (first linked identity; legacy accounts are Google) and store it on the
    // rotated token so later refreshes keep the same answer.
    let auth_provider = match stored_provider {
        Some(provider) => Some(provider),
        None => {
            sqlx::query_scalar::<_, String>(
                "SELECT provider FROM auth_identities
                 WHERE user_id = $1 ORDER BY created_at, provider LIMIT 1",
            )
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?
        }
    };

    if revoked_at.is_some() {
        sqlx::query(
            "UPDATE refresh_tokens SET revoked_at = now()
             WHERE family_id = $1 AND revoked_at IS NULL",
        )
        .bind(family_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(RotateOutcome::Replayed);
    }

    if expires_at <= now {
        sqlx::query("UPDATE refresh_tokens SET revoked_at = now() WHERE id = $1")
            .bind(token_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(RotateOutcome::Expired);
    }

    sqlx::query(
        "UPDATE refresh_tokens
         SET revoked_at = $2, last_used_at = $2, replaced_by = $3
         WHERE id = $1",
    )
    .bind(token_id)
    .bind(now)
    .bind(new_token_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO refresh_tokens (id, family_id, user_id, token_hash, expires_at, auth_provider)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(new_token_id)
    .bind(family_id)
    .bind(user_id)
    .bind(new_token_hash)
    .bind(new_expires_at)
    .bind(auth_provider.as_deref())
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(RotateOutcome::Rotated {
        user_id,
        family_id,
        auth_provider,
    })
}

/// Provider that authenticated a session family. Rows created before 0.7.0 have
/// no stored provider, so fall back to the account's first linked identity
/// (legacy 0.5.0 accounts are Google). Used by `/auth/me` to report honest
/// `authProvider` even for sessions persisted across the upgrade.
pub async fn session_auth_provider(
    pool: &PgPool,
    family_id: Uuid,
    user_id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    let stored = sqlx::query_scalar::<_, String>(
        "SELECT auth_provider FROM refresh_tokens
         WHERE family_id = $1 AND user_id = $2 AND auth_provider IS NOT NULL
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(family_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    if stored.is_some() {
        return Ok(stored);
    }
    sqlx::query_scalar::<_, String>(
        "SELECT provider FROM auth_identities
         WHERE user_id = $1 ORDER BY created_at, provider LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
}

pub async fn revoke_family_by_refresh_hash(
    pool: &PgPool,
    refresh_token_hash: &str,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let family_id: Option<Uuid> =
        sqlx::query_scalar("SELECT family_id FROM refresh_tokens WHERE token_hash = $1")
            .bind(refresh_token_hash)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(family_id) = family_id {
        sqlx::query(
            "UPDATE refresh_tokens SET revoked_at = now()
             WHERE family_id = $1 AND revoked_at IS NULL",
        )
        .bind(family_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn session_family_active(
    pool: &PgPool,
    family_id: Uuid,
    user_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM refresh_tokens
             WHERE family_id = $1 AND user_id = $2
               AND revoked_at IS NULL AND expires_at > now()
         )",
    )
    .bind(family_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
}

// ---------------------------------------------------------------------------
// Computers
// ---------------------------------------------------------------------------

pub async fn list_computers(
    pool: &PgPool,
    owner_id: Uuid,
) -> Result<Vec<ComputerRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {COMPUTER_COLUMNS} FROM computers WHERE owner_id = $1 ORDER BY created_at, id"
    );
    sqlx::query_as::<_, ComputerRow>(&sql)
        .bind(owner_id)
        .fetch_all(pool)
        .await
}

pub async fn get_computer(
    pool: &PgPool,
    computer_id: Uuid,
) -> Result<Option<ComputerRow>, sqlx::Error> {
    let sql = format!("SELECT {COMPUTER_COLUMNS} FROM computers WHERE id = $1");
    sqlx::query_as::<_, ComputerRow>(&sql)
        .bind(computer_id)
        .fetch_optional(pool)
        .await
}

/// Deletes a computer only if it belongs to `owner_id`. Returns the owner id when
/// a row was removed so the caller can notify that account's live sockets.
pub async fn delete_computer(
    pool: &PgPool,
    owner_id: Uuid,
    computer_id: Uuid,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("DELETE FROM computers WHERE id = $1 AND owner_id = $2 RETURNING owner_id")
        .bind(computer_id)
        .bind(owner_id)
        .fetch_optional(pool)
        .await
}

// ---------------------------------------------------------------------------
// Pairing codes
// ---------------------------------------------------------------------------

/// Creates a new code and invalidates any previous unused code of this user, so
/// only the most recently issued pairing code can be used.
pub async fn create_pairing_code(
    pool: &PgPool,
    user_id: Uuid,
    code_id: Uuid,
    code_hash: &str,
    expires_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE pairing_codes SET expires_at = now()
         WHERE user_id = $1 AND used_at IS NULL AND expires_at > now()",
    )
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO pairing_codes (id, user_id, code_hash, expires_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(code_id)
    .bind(user_id)
    .bind(code_hash)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn find_pairing_code(
    pool: &PgPool,
    code_hash: &str,
) -> Result<Option<PairingCodeRow>, sqlx::Error> {
    sqlx::query_as::<_, PairingCodeRow>(
        "SELECT id, user_id, expires_at, used_at FROM pairing_codes WHERE code_hash = $1",
    )
    .bind(code_hash)
    .fetch_optional(pool)
    .await
}

/// Atomically consumes a pairing code and registers the computer + host credential.
/// `SELECT ... FOR UPDATE` guarantees a code can be redeemed only once even under
/// concurrent registration attempts.
#[allow(clippy::too_many_arguments)]
pub async fn register_host_with_pairing_code(
    pool: &PgPool,
    pairing_code_hash: &str,
    computer_id: Uuid,
    credential_id: Uuid,
    host_token_hash: &str,
    name: &str,
    hostname: &str,
    platform: &str,
    public_key: Option<&str>,
    max_devices_per_user: i64,
) -> Result<RegisterHostOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;

    let code_row = sqlx::query(
        "SELECT id, user_id, expires_at, used_at
         FROM pairing_codes WHERE code_hash = $1 FOR UPDATE",
    )
    .bind(pairing_code_hash)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(code_row) = code_row else {
        tx.rollback().await?;
        return Ok(RegisterHostOutcome::NotFound);
    };

    let code_id: Uuid = code_row.get("id");
    let user_id: Uuid = code_row.get("user_id");
    let expires_at: DateTime<Utc> = code_row.get("expires_at");
    let used_at: Option<DateTime<Utc>> = code_row.get("used_at");

    if used_at.is_some() {
        tx.rollback().await?;
        return Ok(RegisterHostOutcome::Used);
    }
    if expires_at <= Utc::now() {
        tx.rollback().await?;
        return Ok(RegisterHostOutcome::Expired);
    }

    let device_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM computers WHERE owner_id = $1")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
    if device_count >= max_devices_per_user {
        tx.rollback().await?;
        return Ok(RegisterHostOutcome::DeviceLimit);
    }

    let returning = format!(
        "INSERT INTO computers (id, owner_id, name, hostname, platform, public_key)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING {COMPUTER_COLUMNS}"
    );
    let computer = sqlx::query_as::<_, ComputerRow>(&returning)
        .bind(computer_id)
        .bind(user_id)
        .bind(name)
        .bind(hostname)
        .bind(platform)
        .bind(public_key)
        .fetch_one(&mut *tx)
        .await?;

    sqlx::query(
        "INSERT INTO host_credentials (id, computer_id, token_hash)
         VALUES ($1, $2, $3)",
    )
    .bind(credential_id)
    .bind(computer_id)
    .bind(host_token_hash)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE pairing_codes
         SET used_at = now(), used_by_computer_id = $2
         WHERE id = $1",
    )
    .bind(code_id)
    .bind(computer_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(RegisterHostOutcome::Registered {
        computer,
        host_id: credential_id,
    })
}

// ---------------------------------------------------------------------------
// Host authentication and presence
// ---------------------------------------------------------------------------

pub async fn find_host_by_token_hash(
    pool: &PgPool,
    token_hash: &str,
) -> Result<Option<HostCredentialRow>, sqlx::Error> {
    sqlx::query_as::<_, HostCredentialRow>(
        "SELECT hc.id AS credential_id, hc.computer_id, c.owner_id
         FROM host_credentials hc
         JOIN computers c ON c.id = hc.computer_id
         WHERE hc.token_hash = $1 AND hc.revoked_at IS NULL",
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
}

pub async fn touch_host_credential(pool: &PgPool, credential_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE host_credentials SET last_used_at = now() WHERE id = $1")
        .bind(credential_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Marks the host online, refreshes `last_seen_at`, and records `last_connected_at`
/// only when the computer transitions from offline to online.
pub async fn host_heartbeat(
    pool: &PgPool,
    computer_id: Uuid,
    now: DateTime<Utc>,
) -> Result<Option<HostHeartbeatOutcome>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let current = sqlx::query("SELECT is_online FROM computers WHERE id = $1 FOR UPDATE")
        .bind(computer_id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(current) = current else {
        tx.rollback().await?;
        return Ok(None);
    };
    let was_online: bool = current.get("is_online");

    let returning = format!(
        "UPDATE computers
         SET is_online = TRUE,
             last_seen_at = $2,
             last_connected_at = CASE WHEN is_online THEN last_connected_at ELSE $2 END,
             updated_at = $2
         WHERE id = $1
         RETURNING {COMPUTER_COLUMNS}"
    );
    let computer = sqlx::query_as::<_, ComputerRow>(&returning)
        .bind(computer_id)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;

    Ok(Some(HostHeartbeatOutcome {
        became_online: !was_online,
        computer,
    }))
}

pub async fn host_mark_offline(
    pool: &PgPool,
    computer_id: Uuid,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE computers
         SET is_online = FALSE, updated_at = now()
         WHERE id = $1 AND is_online = TRUE
         RETURNING owner_id",
    )
    .bind(computer_id)
    .fetch_optional(pool)
    .await
}

/// Offline transition for hosts whose heartbeat is older than `cutoff`.
/// Returns the distinct owner ids whose device list changed.
pub async fn mark_stale_hosts_offline(
    pool: &PgPool,
    cutoff: DateTime<Utc>,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE computers
         SET is_online = FALSE, updated_at = now()
         WHERE is_online = TRUE
           AND (last_seen_at IS NULL OR last_seen_at < $1)
         RETURNING owner_id",
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await
}

pub async fn mark_all_hosts_offline(pool: &PgPool) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE computers
         SET is_online = FALSE, updated_at = now()
         WHERE is_online = TRUE
         RETURNING owner_id",
    )
    .fetch_all(pool)
    .await
}

/// Helper used by tests and maintenance to inspect ownership without exposing it
/// through the API.
pub async fn debug_count_rows(pool: &PgPool, table: &str) -> Result<i64, sqlx::Error> {
    let row: PgRow = match table {
        "users" => {
            sqlx::query("SELECT count(*) AS c FROM users")
                .fetch_one(pool)
                .await?
        }
        "computers" => {
            sqlx::query("SELECT count(*) AS c FROM computers")
                .fetch_one(pool)
                .await?
        }
        "pairing_codes" => {
            sqlx::query("SELECT count(*) AS c FROM pairing_codes")
                .fetch_one(pool)
                .await?
        }
        "refresh_tokens" => {
            sqlx::query("SELECT count(*) AS c FROM refresh_tokens")
                .fetch_one(pool)
                .await?
        }
        "auth_identities" => {
            sqlx::query("SELECT count(*) AS c FROM auth_identities")
                .fetch_one(pool)
                .await?
        }
        "auth_oauth_flows" => {
            sqlx::query("SELECT count(*) AS c FROM auth_oauth_flows")
                .fetch_one(pool)
                .await?
        }
        "email_auth_challenges" => {
            sqlx::query("SELECT count(*) AS c FROM email_auth_challenges")
                .fetch_one(pool)
                .await?
        }
        _ => return Err(sqlx::Error::Protocol("unknown table".into())),
    };
    Ok(row.get("c"))
}
