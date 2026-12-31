-- ZanshinDesk 0.7.1: Android client device info attached to pairing codes and
-- shown on the paired computer.
--
-- Purely additive. Existing users, identities, computers, host credentials,
-- pairing codes and refresh sessions remain valid; rows created before 0.7.1
-- simply have NULL in the new columns. IF NOT EXISTS keeps the migration safe
-- on databases that already received these columns.
--
-- Only the safe, user-facing fields sent by the Android app are stored here:
-- device name, model, platform ("android") and OS version. No IP address,
-- hardware serial, advertising id or account token is ever persisted, and none
-- of these columns is used to identify a device.

ALTER TABLE pairing_codes ADD COLUMN IF NOT EXISTS client_device_name TEXT;
ALTER TABLE pairing_codes ADD COLUMN IF NOT EXISTS client_device_model TEXT;
ALTER TABLE pairing_codes ADD COLUMN IF NOT EXISTS client_device_platform TEXT;
ALTER TABLE pairing_codes ADD COLUMN IF NOT EXISTS client_device_os_version TEXT;

ALTER TABLE computers ADD COLUMN IF NOT EXISTS client_device_name TEXT;
ALTER TABLE computers ADD COLUMN IF NOT EXISTS client_device_model TEXT;
ALTER TABLE computers ADD COLUMN IF NOT EXISTS client_device_platform TEXT;
ALTER TABLE computers ADD COLUMN IF NOT EXISTS client_device_os_version TEXT;
-- Last time the Android client issued a pairing code for this account or the
-- computer was paired from that client. Used only for "last activity" display.
ALTER TABLE computers ADD COLUMN IF NOT EXISTS client_last_active_at TIMESTAMPTZ;
