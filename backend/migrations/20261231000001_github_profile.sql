-- ZanshinDesk 0.7.0: GitHub profile fields and session auth provider
--
-- Purely additive. Existing users, identities, computers, host credentials,
-- pairing codes and refresh sessions remain valid; rows created before 0.7.0
-- simply have NULL in the new columns.

-- Public GitHub login/handle (e.g. "octocat") for profile display. This is
-- NOT a token or secret. The avatar URL is already stored in users.picture_url.
ALTER TABLE users ADD COLUMN github_login TEXT;

-- Public login/handle carried from the provider during an OAuth account-link
-- flow, so the linked profile can be stored when the authenticated app redeems
-- the one-time ticket.
ALTER TABLE auth_oauth_flows ADD COLUMN result_provider_login TEXT;

-- Provider that authenticated a refresh-token session family: google, yandex,
-- github or email. NULL only for sessions issued before 0.7.0; those fall back
-- to the account's first linked identity.
ALTER TABLE refresh_tokens ADD COLUMN auth_provider TEXT;
