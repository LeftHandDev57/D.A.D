//! Auth configuration (port of the defaults and `resolve` in auth/src/auth.ts, fixed to the one configuration the
//! pool Worker passes in worker/src/index.ts `auth()`): trust levels, issuer and audience, paths, lifetimes and the
//! per-action rate-limit rules.
use super::password::Argon2Params;
use super::rauthy::{Client, DEFAULT_ISSUER};
use crate::ratelimit::Rule;

pub const MIN: i64 = 60;
pub const HOUR: i64 = 3600;
pub const DAY: i64 = 86400;

/// docs/phase1-argon2-spike.md
pub const ARGON2: Argon2Params = Argon2Params { m: 19456, t: 2, p: 1 };

/// Trust levels in order; a new account starts at the first, and a confirmed address moves it to `after_verify`.
pub const TRUST: [&str; 4] = ["unverified", "pending", "teacher", "admin"];
pub const AFTER_VERIFY: &str = "pending";
pub const APPROVED_LEVEL: &str = "teacher";
pub const ADMIN_LEVELS: [&str; 1] = ["admin"];

pub struct Paths {
    pub signup: &'static str,
    pub login: &'static str,
    pub refresh: &'static str,
    pub logout: &'static str,
    pub verify: &'static str,
    pub resend: &'static str,
    pub forgot: &'static str,
    pub reset: &'static str,
    pub me: &'static str,
    pub account: &'static str,
    pub export: &'static str,
    pub enrol: &'static str,
    pub enrolment_code: &'static str,
    pub reauth: &'static str,
    pub reapply: &'static str,
    pub admin: &'static str,
    pub admin_revoke: &'static str,
}

pub const PATHS: Paths = Paths {
    signup: "/auth/signup",
    login: "/auth/login",
    refresh: "/auth/refresh",
    logout: "/auth/logout",
    verify: "/auth/verify",
    resend: "/auth/resend",
    forgot: "/auth/forgot",
    reset: "/auth/reset",
    me: "/me",
    account: "/account",
    export: "/account/export",
    enrol: "/auth/device/enrol",
    enrolment_code: "/auth/device/enrolment-code",
    reauth: "/auth/reauth",
    reapply: "/account/reapply",
    admin: "/admin",
    // The pool Worker overrides this one (`paths: { adminRevoke: "/revoke-teacher" }`).
    admin_revoke: "/revoke-teacher",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Signup,
    Login,
    Refresh,
    Verify,
    Resend,
    Forgot,
    Reset,
    Delete,
    Enrol,
    Reauth,
    Admin,
    Reapply,
}

pub struct FailureLimits {
    pub per_account_ip: Rule,
    pub per_account: &'static [Rule],
    pub per_device: &'static [Rule],
    pub per_account_device: &'static [Rule],
}

#[derive(Default)]
pub struct ActionLimits {
    pub ip: &'static [Rule],
    pub account: &'static [Rule],
    pub ip_account: &'static [Rule],
    pub ip_failed: &'static [Rule],
    pub failures: Option<FailureLimits>,
}

macro_rules! r {
    ($limit:expr, $window:expr) => {
        Rule { limit: $limit, window_seconds: $window }
    };
}

/// How long a claim on a one-time code lasts before another request may claim it.
pub const LEASE_MS: i64 = 30_000;
/// Wrong passwords allowed with one enrolment code before it is burned.
pub const ENROL_MAX_FAILURES: i64 = 5;
/// Enrolment codes per account per 24 h (all sources).
pub const ENROL_DAILY: i64 = 5;
pub const UA_MAX: usize = 256;

pub fn limits(a: Action) -> ActionLimits {
    match a {
        // Generous per IP because a school's staff may share one NAT address.
        Action::Signup => ActionLimits { ip: &[r!(20, HOUR)], account: &[r!(5, HOUR)], ..Default::default() },
        Action::Login => ActionLimits {
            // Every attempt counts per IP (this bounds hashing CPU). Per account only failures count.
            ip: &[r!(60, 5 * MIN), r!(300, HOUR)],
            // Every failed login gets its per-IP charge back within this separate allowance, so floods of wrong
            // passwords cannot starve real logins on a shared address.
            ip_failed: &[r!(120, 5 * MIN)],
            failures: Some(FailureLimits {
                per_account_ip: r!(5, 15 * MIN),
                // 30 an hour stops bursts; 100 a day caps a patient attacker who stays under the hourly rule.
                per_account: &[r!(30, HOUR), r!(100, DAY)],
                per_device: &[r!(10, 15 * MIN), r!(20, DAY)],
                // All of an account's devices together; never part of the lockdown that refuses other logins.
                per_account_device: &[r!(40, DAY)],
            }),
            ..Default::default()
        },
        Action::Refresh => ActionLimits { ip: &[r!(120, MIN)], ..Default::default() },
        // Verify and reset charge the IP only for an invalid token, so junk never blocks a valid link.
        Action::Verify => ActionLimits { ip: &[r!(30, HOUR)], ..Default::default() },
        // Resend and forgot: only per (IP, address), so junk aimed at other addresses never uses up an owner's allowance.
        Action::Resend | Action::Forgot => ActionLimits { ip_account: &[r!(5, HOUR)], ..Default::default() },
        // Charged only for an unknown enrolment code.
        Action::Enrol => ActionLimits { ip: &[r!(20, HOUR)], ..Default::default() },
        // Re-entering the password for a sudo token: its own per-account limiter, like deletion.
        Action::Reauth | Action::Delete => ActionLimits { ip: &[r!(20, HOUR)], account: &[r!(5, HOUR), r!(10, DAY)], ..Default::default() },
        Action::Admin => ActionLimits { ip: &[r!(600, 5 * MIN)], account: &[r!(600, 5 * MIN)], ..Default::default() },
        Action::Reapply => ActionLimits { ip: &[r!(20, HOUR)], account: &[r!(5, DAY)], ..Default::default() },
        Action::Reset => ActionLimits { ip: &[r!(20, HOUR)], ..Default::default() },
    }
}

pub struct AuthConfig {
    /// 32+ characters; the one secret the six purpose keys are derived from.
    pub secret: String,
    /// Exact origins of the web build.
    pub allowed_origins: Vec<String>,
    pub issuer: String,
    pub audience: String,
    pub argon2: Argon2Params,
    pub cookie_name: String,
    pub device_cookie_name: String,
    pub access_ttl: i64,
    pub refresh_ttl: i64,
    pub session_max: i64,
    pub grace_ms: i64,
    pub device_ttl: i64,
    pub mail_gap_ms: i64,
    pub mail_ceiling: i64,
    pub outstanding_links: i64,
    pub enrol_ttl: i64,
    pub verify_ttl: i64,
    pub reset_ttl: i64,
    pub tombstone_ttl: i64,
    pub min_password: usize,
    /// Never-confirmed accounts are removed after a week, freeing a squatted address.
    pub purge_unverified_after: i64,
    pub reapply_cooldown: i64,
    pub escalate_after: i64,
    pub digest: bool,
    pub bulk_reject_max: i64,
    pub admin_proposal_ttl: i64,
    pub admin_self_confirm_after: i64,
    /// Whether people may still sign in, sign up or reset with a password (`VERSHION_PASSWORD_LOGIN`; anything but
    /// `off` allows it). Read the effective answer through `passwords_allowed`, which also honours the deadline.
    pub password_login: bool,
    /// `VERSHION_PASSWORD_LOGIN_UNTIL`: the instant (epoch milliseconds) after which passwords behave as off.
    pub password_login_until: Option<i64>,
    /// `DAD_RAUTHY_DEV=1`: today's localhost LeftHandDev clients are accepted. A configured client enables the routes
    /// too; read the effective answer through `rauthy_enabled`.
    pub lefthanddev: bool,
    /// `DAD_RAUTHY_ISSUER`: where the code is redeemed and which `iss` the id_token must carry (no trailing slash).
    pub rauthy_issuer: String,
    /// The web client (`DAD_RAUTHY_CLIENT_ID` + `DAD_RAUTHY_REDIRECT`) and its one redirect URI. `None`: no web
    /// LeftHandDev sign-in on this deployment.
    pub rauthy_web: Option<Client>,
    /// The desktop client (`DAD_RAUTHY_DESKTOP_CLIENT_ID` + `DAD_RAUTHY_DESKTOP_REDIRECT`) and its one redirect URI.
    pub rauthy_desktop: Option<Client>,
}

/// An exact origin: `scheme://host[:port]`, no path, no wildcard, and unchanged by URL normalisation.
fn exact_origin(o: &str) -> bool {
    if o.contains('*') {
        return false;
    }
    let Some((scheme, rest)) = o.split_once("://") else { return false };
    matches!(scheme, "http" | "https") && !rest.is_empty() && !rest.contains(['/', '?', '#', '@', ' ']) && rest == rest.to_ascii_lowercase()
}

/// A host the browser reaches on this machine: the only place a plain-http address is allowed.
fn loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

/// A variable's value, trimmed, or None when it is unset or blank.
fn nonempty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// A redirect URI the browser can come back to: absolute https (plain http only on loopback), no query, no fragment,
/// no user name or password. It is compared as a string everywhere, so it is never rewritten.
fn redirect_usable(uri: &str) -> bool {
    let Ok(u) = url::Url::parse(uri) else { return false };
    let host = u.host_str().unwrap_or("");
    (u.scheme() == "https" || (u.scheme() == "http" && loopback(host)))
        && !host.is_empty()
        && u.username().is_empty()
        && u.password().is_none()
        && u.query().is_none()
        && u.fragment().is_none()
}

/// An issuer without its trailing slash, so `{issuer}/oidc/token` and `{issuer}/` for `iss` both come out right.
fn issuer_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/').to_string();
    let u = url::Url::parse(&trimmed).ok()?;
    let host = u.host_str()?;
    ((u.scheme() == "https" || (u.scheme() == "http" && loopback(host)))
        && !host.is_empty()
        && u.username().is_empty()
        && u.password().is_none()
        && u.query().is_none()
        && u.fragment().is_none())
    .then_some(trimmed)
}

/// One configured client, from its two variables. Both or neither: a half pair would redeem codes for a client nobody
/// registered, so it is reported and left off.
fn client_pair(id_var: &str, redirect_var: &str, get: &impl Fn(&str) -> Option<String>) -> Option<Client> {
    let (id, redirect) = (nonempty(get(id_var)), nonempty(get(redirect_var)));
    match (id, redirect) {
        (None, None) => None,
        (Some(_), None) => {
            tracing::error!("auth: {id_var} is set but {redirect_var} is not: LeftHandDev sign-in with that client is off");
            None
        }
        (None, Some(_)) => {
            tracing::error!("auth: {redirect_var} is set but {id_var} is not: LeftHandDev sign-in with that client is off");
            None
        }
        (Some(_), Some(redirect)) if !redirect_usable(&redirect) => {
            tracing::error!("auth: {redirect_var} must be an https URL (http only on loopback) with no query or fragment: LeftHandDev sign-in with that client is off");
            None
        }
        (Some(id), Some(redirect)) => Some(Client::new(&id, &redirect)),
    }
}

impl AuthConfig {
    /// Fails (with the Worker's messages) on a short secret or an origin that is not exact.
    pub fn new(secret: &str, allowed_origins: Vec<String>) -> Result<AuthConfig, String> {
        if secret.chars().count() < 32 {
            return Err("auth: secret must be at least 32 characters".into());
        }
        for o in &allowed_origins {
            if !exact_origin(o) {
                return Err(format!("auth: allowed origin must be an exact origin: {o}"));
            }
        }
        Ok(AuthConfig {
            secret: secret.to_string(),
            allowed_origins,
            issuer: "vershion-pool".into(),
            audience: "vershion-pool".into(),
            argon2: ARGON2,
            cookie_name: "__Host-refresh".into(),
            device_cookie_name: "__Host-device".into(),
            access_ttl: 15 * MIN,
            refresh_ttl: 30 * DAY,
            session_max: 90 * DAY,
            grace_ms: 10_000,
            device_ttl: 90 * DAY,
            mail_gap_ms: 120_000,
            mail_ceiling: 10,
            outstanding_links: 3,
            enrol_ttl: 15 * MIN,
            verify_ttl: DAY,
            reset_ttl: HOUR,
            tombstone_ttl: 14 * DAY,
            min_password: 10,
            purge_unverified_after: 7 * DAY,
            reapply_cooldown: 7 * DAY,
            escalate_after: 48 * HOUR,
            digest: false,
            bulk_reject_max: 50,
            admin_proposal_ttl: 3 * DAY,
            admin_self_confirm_after: DAY,
            password_login: true,
            password_login_until: None,
            lefthanddev: false,
            rauthy_issuer: DEFAULT_ISSUER.to_string(),
            rauthy_web: None,
            rauthy_desktop: None,
        })
    }

    /// Reads the sign-in switches from the environment (`get` is the lookup, so tests never touch the real one).
    /// Passwords stay ON unless `VERSHION_PASSWORD_LOGIN` is `off`, and an `off` (or a deadline) while LeftHandDev
    /// sign-in is not enabled is ignored with an error: switching passwords off with no other way in would lock
    /// everybody out. An unreadable deadline is ignored the same way (passwords stay on, loudly).
    ///
    /// LeftHandDev sign-in is configuration, not a build flag: the issuer (`DAD_RAUTHY_ISSUER`) and one client with its
    /// exact redirect URI per build (`DAD_RAUTHY_CLIENT_ID`/`DAD_RAUTHY_REDIRECT`,
    /// `DAD_RAUTHY_DESKTOP_CLIENT_ID`/`DAD_RAUTHY_DESKTOP_REDIRECT`) are read here. `DAD_RAUTHY_DEV=1` keeps today's
    /// localhost clients. Half a pair, or a redirect the browser could not come back to, leaves that build off and
    /// says so: nothing is guessed at.
    pub fn apply_sign_in_env(&mut self, get: impl Fn(&str) -> Option<String>) {
        self.lefthanddev = get("DAD_RAUTHY_DEV").as_deref() == Some("1");
        if let Some(raw) = nonempty(get("DAD_RAUTHY_ISSUER")) {
            match issuer_url(&raw) {
                Some(issuer) => self.rauthy_issuer = issuer,
                None => tracing::error!("auth: DAD_RAUTHY_ISSUER must be an https address: {raw} is ignored, the default issuer is used"),
            }
        }
        self.rauthy_web = client_pair("DAD_RAUTHY_CLIENT_ID", "DAD_RAUTHY_REDIRECT", &get);
        self.rauthy_desktop = client_pair("DAD_RAUTHY_DESKTOP_CLIENT_ID", "DAD_RAUTHY_DESKTOP_REDIRECT", &get);
        let off = get("VERSHION_PASSWORD_LOGIN").is_some_and(|v| v.trim().eq_ignore_ascii_case("off"));
        let until = match get("VERSHION_PASSWORD_LOGIN_UNTIL").map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
            None => None,
            Some(v) => match v.parse::<i64>() {
                Ok(secs) if secs > 0 => Some(secs.saturating_mul(1000)),
                _ => {
                    tracing::error!("auth: VERSHION_PASSWORD_LOGIN_UNTIL is not a number of unix seconds: ignored, passwords stay on");
                    None
                }
            },
        };
        self.password_login = true;
        self.password_login_until = None;
        if (off || until.is_some()) && !self.rauthy_enabled() {
            tracing::error!("auth: passwords are set to switch off but LeftHandDev sign-in is not enabled (DAD_RAUTHY_DEV or a configured client): passwords stay on");
            return;
        }
        self.password_login = !off;
        self.password_login_until = until;
    }

    /// LeftHandDev sign-in is available: `DAD_RAUTHY_DEV=1`, or a client configured for either build.
    pub fn rauthy_enabled(&self) -> bool {
        self.lefthanddev || self.rauthy_web.is_some() || self.rauthy_desktop.is_some()
    }

    /// Whether password sign-in, sign-up, reset and the other password routes work at `now_ms`.
    pub fn passwords_allowed(&self, now_ms: i64) -> bool {
        self.password_login && self.password_login_until.is_none_or(|until| now_ms < until)
    }

    pub fn is_allowed_origin(&self, origin: &str) -> bool {
        self.allowed_origins.iter().any(|o| o == origin)
    }
}

pub fn trust_rank(level: &str) -> Option<usize> {
    TRUST.iter().position(|t| *t == level)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn the_secret_and_origins_are_validated_with_the_workers_messages() {
        assert!(AuthConfig::new("short", vec![]).err().unwrap().contains("at least 32 characters"));
        assert!(AuthConfig::new(&"x".repeat(31), vec![]).is_err());
        assert!(AuthConfig::new(SECRET, vec![]).is_ok());
        let ok = vec!["https://app.example.org".to_string(), "http://localhost:5173".to_string()];
        let c = AuthConfig::new(SECRET, ok).unwrap();
        assert!(c.is_allowed_origin("https://app.example.org") && !c.is_allowed_origin("https://app.example.org/") && !c.is_allowed_origin("https://evil.example"));
        for bad in ["*", "https://*.example.org", "https://app.example.org/", "https://app.example.org/path", "app.example.org", "ftp://x.example", "https://App.Example.org", "https://u@app.example.org", ""] {
            let e = AuthConfig::new(SECRET, vec![bad.to_string()]).err();
            assert_eq!(e, Some(format!("auth: allowed origin must be an exact origin: {bad}")), "{bad:?}");
        }
    }

    #[test]
    fn lifetimes_match_the_workers_defaults_for_the_pool() {
        let c = AuthConfig::new(SECRET, vec![]).unwrap();
        assert_eq!((c.issuer.as_str(), c.audience.as_str(), c.argon2), ("vershion-pool", "vershion-pool", Argon2Params { m: 19456, t: 2, p: 1 }));
        assert_eq!((c.access_ttl, c.refresh_ttl, c.session_max, c.grace_ms), (900, 30 * 86400, 90 * 86400, 10_000));
        assert_eq!((c.verify_ttl, c.reset_ttl, c.tombstone_ttl, c.purge_unverified_after), (86400, 3600, 14 * 86400, 7 * 86400));
        assert_eq!((c.mail_gap_ms, c.mail_ceiling, c.outstanding_links, c.min_password, c.enrol_ttl), (120_000, 10, 3, 10, 900));
        assert_eq!((c.cookie_name.as_str(), c.device_cookie_name.as_str()), ("__Host-refresh", "__Host-device"));
    }

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn passwords_are_on_by_default_and_off_only_when_the_switch_says_off_with_leftanddev_enabled() {
        let now = 1_800_000_000_000;
        let mut c = AuthConfig::new(SECRET, vec![]).unwrap();
        assert!(c.passwords_allowed(now) && !c.lefthanddev, "default: on");
        for on in [&[][..], &[("DAD_RAUTHY_DEV", "1")], &[("DAD_RAUTHY_DEV", "1"), ("VERSHION_PASSWORD_LOGIN", "on")], &[("DAD_RAUTHY_DEV", "1"), ("VERSHION_PASSWORD_LOGIN", "0")], &[("DAD_RAUTHY_DEV", "1"), ("VERSHION_PASSWORD_LOGIN", "")]] {
            c.apply_sign_in_env(env(on));
            assert!(c.passwords_allowed(now), "{on:?}: anything but off allows passwords");
        }
        c.apply_sign_in_env(env(&[("DAD_RAUTHY_DEV", "1"), ("VERSHION_PASSWORD_LOGIN", "off")]));
        assert!(!c.passwords_allowed(now) && c.lefthanddev);
        // Off with no LeftHandDev sign-in would lock everyone out: stays on.
        c.apply_sign_in_env(env(&[("VERSHION_PASSWORD_LOGIN", "off")]));
        assert!(c.passwords_allowed(now) && !c.lefthanddev);
        c.apply_sign_in_env(env(&[("DAD_RAUTHY_DEV", "0"), ("VERSHION_PASSWORD_LOGIN", "off"), ("VERSHION_PASSWORD_LOGIN_UNTIL", "5")]));
        assert!(c.passwords_allowed(now), "a deadline without LeftHandDev is ignored too");
    }

    /// The LeftHandDev clients are configuration: a deployment states its own client and redirect per build, and a
    /// half pair or a redirect the browser could not come back to leaves that build off instead of guessing.
    #[test]
    fn the_leftanddev_clients_and_issuer_come_from_configuration() {
        let mut c = AuthConfig::new(SECRET, vec![]).unwrap();
        assert_eq!(c.rauthy_issuer, "https://login.lefthanddev.com/auth/v1", "the hosted issuer by default");
        assert!(!c.rauthy_enabled() && c.rauthy_web.is_none() && c.rauthy_desktop.is_none() && !c.lefthanddev);

        c.apply_sign_in_env(env(&[
            ("DAD_RAUTHY_CLIENT_ID", " dad-web "),
            ("DAD_RAUTHY_REDIRECT", "https://dad.lefthanddev.com/account/rauthy/index.html"),
            ("DAD_RAUTHY_DESKTOP_CLIENT_ID", "dad-desktop"),
            ("DAD_RAUTHY_DESKTOP_REDIRECT", "http://127.0.0.1:8796/auth/callback"),
            ("DAD_RAUTHY_ISSUER", "https://login.lefthanddev.com/auth/v1/"),
        ]));
        assert!(c.rauthy_enabled() && !c.lefthanddev, "two clients, no development flag");
        let web = c.rauthy_web.clone().unwrap();
        assert_eq!((web.id.as_str(), web.redirect.as_str()), ("dad-web", "https://dad.lefthanddev.com/account/rauthy/index.html"));
        assert_eq!(c.rauthy_desktop.as_ref().unwrap().redirect, "http://127.0.0.1:8796/auth/callback", "the app's own loopback listener");
        assert_eq!(c.rauthy_issuer, "https://login.lefthanddev.com/auth/v1", "no trailing slash, however it was written");

        // A configured client is a way in, so passwords may be switched off next to it.
        c.apply_sign_in_env(env(&[
            ("VERSHION_PASSWORD_LOGIN", "off"),
            ("DAD_RAUTHY_CLIENT_ID", "w"),
            ("DAD_RAUTHY_REDIRECT", "https://dad.lefthanddev.com/account/rauthy/index.html"),
        ]));
        assert!(!c.passwords_allowed(1) && !c.lefthanddev);

        // Half a pair, or a redirect the browser could not come back to: that build is off, nothing is guessed.
        for pairs in [
            &[("DAD_RAUTHY_CLIENT_ID", "w")][..],
            &[("DAD_RAUTHY_REDIRECT", "https://dad.lefthanddev.com/account/rauthy/index.html")][..],
            &[("DAD_RAUTHY_DESKTOP_CLIENT_ID", "d")][..],
            &[("DAD_RAUTHY_CLIENT_ID", "   ")][..],
            &[("DAD_RAUTHY_CLIENT_ID", "w"), ("DAD_RAUTHY_REDIRECT", "http://dad.lefthanddev.com/account/rauthy/index.html")][..],
            &[("DAD_RAUTHY_CLIENT_ID", "w"), ("DAD_RAUTHY_REDIRECT", "https://dad.lefthanddev.com/account/rauthy/index.html?x=1")][..],
            &[("DAD_RAUTHY_CLIENT_ID", "w"), ("DAD_RAUTHY_REDIRECT", "https://dad.lefthanddev.com/account/rauthy/index.html#x")][..],
            &[("DAD_RAUTHY_CLIENT_ID", "w"), ("DAD_RAUTHY_REDIRECT", "dad.lefthanddev.com/cb")][..],
            &[("DAD_RAUTHY_CLIENT_ID", "w"), ("DAD_RAUTHY_REDIRECT", "https://u:p@dad.lefthanddev.com/cb")][..],
            &[("DAD_RAUTHY_DESKTOP_CLIENT_ID", "d"), ("DAD_RAUTHY_DESKTOP_REDIRECT", "ftp://127.0.0.1/cb")][..],
        ] {
            c.apply_sign_in_env(env(pairs));
            assert!(c.rauthy_web.is_none() && c.rauthy_desktop.is_none() && !c.rauthy_enabled(), "{pairs:?}");
            assert!(c.passwords_allowed(1), "and passwords stay on when that was the only other way in");
        }

        // An issuer that is not an address falls back to the hosted one (loudly); any https address is used as written.
        c.apply_sign_in_env(env(&[("DAD_RAUTHY_ISSUER", "login.example.org")]));
        assert_eq!(c.rauthy_issuer, "https://login.lefthanddev.com/auth/v1");
        c.apply_sign_in_env(env(&[("DAD_RAUTHY_ISSUER", "https://login.example.org/auth/v1")]));
        assert_eq!(c.rauthy_issuer, "https://login.example.org/auth/v1");
        // The development clients stay a flag of their own.
        c.apply_sign_in_env(env(&[("DAD_RAUTHY_DEV", "1")]));
        assert!(c.lefthanddev && c.rauthy_enabled() && c.rauthy_web.is_none());
    }

    #[test]
    fn the_deadline_is_unix_seconds_and_an_unreadable_one_keeps_passwords_on() {
        let mut c = AuthConfig::new(SECRET, vec![]).unwrap();
        c.apply_sign_in_env(env(&[("DAD_RAUTHY_DEV", "1"), ("VERSHION_PASSWORD_LOGIN_UNTIL", "1800000000")]));
        assert_eq!(c.password_login_until, Some(1_800_000_000_000));
        assert!(c.passwords_allowed(1_800_000_000_000 - 1) && !c.passwords_allowed(1_800_000_000_000), "off from that instant (milliseconds)");
        for bad in ["soon", "-5", "0", "1.5", "2026-12-31"] {
            c.apply_sign_in_env(env(&[("DAD_RAUTHY_DEV", "1"), ("VERSHION_PASSWORD_LOGIN_UNTIL", bad)]));
            assert!(c.passwords_allowed(i64::MAX - 1) && c.password_login_until.is_none(), "{bad}");
        }
    }

    #[test]
    fn trust_levels_are_ordered_and_a_confirmed_address_lands_on_pending() {
        assert_eq!(trust_rank("unverified"), Some(0));
        assert!(trust_rank(AFTER_VERIFY) < trust_rank(APPROVED_LEVEL) && trust_rank(APPROVED_LEVEL) < trust_rank("admin"));
        assert_eq!(trust_rank("nobody"), None);
        assert!(ADMIN_LEVELS.iter().all(|l| trust_rank(l).is_some()));
    }

    #[test]
    fn paths_and_the_overridden_revoke_path() {
        assert_eq!((PATHS.login, PATHS.refresh, PATHS.me, PATHS.enrol, PATHS.export), ("/auth/login", "/auth/refresh", "/me", "/auth/device/enrol", "/account/export"));
        assert_eq!(PATHS.admin_revoke, "/revoke-teacher");
    }

    #[test]
    fn login_limits_are_the_documented_ones() {
        let l = limits(Action::Login);
        assert_eq!(l.ip.iter().map(|r| (r.limit, r.window_seconds)).collect::<Vec<_>>(), [(60, 300), (300, 3600)]);
        assert_eq!(l.ip_failed[0].limit, 120);
        let f = l.failures.unwrap();
        assert_eq!((f.per_account_ip.limit, f.per_account_ip.window_seconds), (5, 900));
        assert_eq!(f.per_account.len() + f.per_device.len() + f.per_account_device.len(), 5);
        assert_eq!(limits(Action::Refresh).ip[0].limit, 120);
        assert_eq!(limits(Action::Resend).ip_account[0].limit, 5);
        assert_eq!(limits(Action::Forgot).ip_account[0].limit, 5);
        assert!(limits(Action::Resend).ip.is_empty(), "no per-IP cap on mail actions");
        assert_eq!(limits(Action::Delete).account.len(), 2);
        assert_eq!(limits(Action::Reauth).account[1].window_seconds, 86400);
    }
}
