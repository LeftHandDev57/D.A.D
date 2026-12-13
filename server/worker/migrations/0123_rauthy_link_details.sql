-- How and when a LeftHandDev subject was joined to its D.A.D account: 'email' (the verified address matched),
-- 'signup' (the sign-in made the account) or 'password' (a signed-in person re-entered their password and linked).
-- Rows from before this migration have neither.
ALTER TABLE rauthy_identities ADD COLUMN linked_at INTEGER;
ALTER TABLE rauthy_identities ADD COLUMN how TEXT;
