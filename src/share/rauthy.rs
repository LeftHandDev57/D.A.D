//! OpenID Connect client for LeftHandDev sign-in. Rauthy sees the user's credentials in the system browser.
//!
//! There is nothing to build in: the server says which issuer and which client to use (`GET /auth/methods`), and this
//! page uses the client whose redirect URI lives on its own origin. The same build therefore signs in on
//! `http://127.0.0.1:8781` (the development clients) and on the hosted app.
use super::api::{ApiError, Rauthy, RauthyClient};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

fn failure(message: &str) -> ApiError {
    ApiError::BadReply(message.into())
}

fn random() -> Result<String, ApiError> {
    let mut bytes = [0; 32];
    getrandom::getrandom(&mut bytes).map_err(|_| failure("Could not start secure sign-in."))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// `scheme://host[:port]` of an address, lower-cased: the origin a browser reports for the page that serves it.
pub fn origin_of(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains(['@', ' ', '\\']) {
        return None;
    }
    Some(format!("{}://{}", scheme.to_ascii_lowercase(), authority.to_ascii_lowercase()))
}

/// The port and path of a redirect URI this computer can answer on (`http://127.0.0.1:8796/auth/callback`), or None
/// when the address is not one the app can receive. A desktop app can only ever be reached on loopback.
pub fn loopback_target(redirect: &str) -> Option<(u16, String)> {
    let u = url::Url::parse(redirect).ok()?;
    let host = u.host_str()?;
    if u.scheme() != "http" || !matches!(host, "127.0.0.1" | "localhost" | "::1") {
        return None;
    }
    let port = u.port_or_known_default()?;
    if u.query().is_some() || u.fragment().is_some() {
        return None;
    }
    Some((port, u.path().to_string()))
}

/// The client this page signs in with: the one whose redirect URI is on this page's own origin (a browser), or the one
/// this computer can answer on (the desktop app). `page_origin` is None on the desktop.
pub fn pick<'a>(config: &'a Rauthy, page_origin: Option<&str>) -> Option<&'a RauthyClient> {
    match page_origin {
        Some(origin) => config.clients.iter().find(|c| origin_of(&c.redirect).as_deref() == Some(origin)),
        None => config.clients.iter().find(|c| loopback_target(&c.redirect).is_some()),
    }
}

/// What the person is asked at LeftHandDev.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt {
    /// An ordinary sign-in: an existing LeftHandDev session may answer it.
    Normal,
    /// "Prove it is you now": LeftHandDev asks for the credentials again (`prompt=login&max_age=0`), so the id_token's
    /// `auth_time` is fresh. The server accepts nothing older than two minutes for linking an account or for the
    /// five-minute step before a sensitive change.
    Fresh,
}

/// The LeftHandDev address a sign-in is sent to, for one configured client. Pure, so a test can read what is asked.
fn authorize_url(config: &Rauthy, client: &RauthyClient, state: &str, nonce: &str, challenge: &str, prompt: Prompt) -> url::Url {
    let mut url = url::Url::parse(&format!("{}/oidc/authorize", config.issuer.trim_end_matches('/'))).unwrap();
    url.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("client_id", client.client_id.as_str()),
        ("redirect_uri", client.redirect.as_str()),
        ("scope", "openid profile email"),
        ("state", state),
        ("nonce", nonce),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
    ]);
    if prompt == Prompt::Fresh {
        url.query_pairs_mut().extend_pairs([("prompt", "login"), ("max_age", "0")]);
    }
    url
}

pub struct Login {
    state: String,
    verifier: String,
    nonce: String,
    /// The redirect URI this sign-in used. It goes back with the code, so the server can check it is its own.
    redirect: String,
    #[cfg(not(target_arch = "wasm32"))]
    listener: std::net::TcpListener,
    /// The path that listener answers on, from the redirect URI itself.
    #[cfg(not(target_arch = "wasm32"))]
    path: String,
    /// Tests only: a sign-in that "already happened", so no browser opens and no port is used.
    #[cfg(test)]
    canned: bool,
}

/// Tests only: a [`Login`] whose [`Login::finish`] hands back fixed values (the code is `canned-code`).
#[cfg(test)]
pub fn canned() -> Login {
    Login {
        state: "state".into(),
        verifier: "v".repeat(43),
        nonce: "n".repeat(43),
        redirect: "http://127.0.0.1:8796/auth/callback".into(),
        #[cfg(not(target_arch = "wasm32"))]
        listener: std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
        #[cfg(not(target_arch = "wasm32"))]
        path: "/auth/callback".into(),
        canned: true,
    }
}

pub fn begin(config: &Rauthy, prompt: Prompt) -> Result<Login, ApiError> {
    let state = random()?;
    let verifier = random()?;
    let nonce = random()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    #[cfg(target_arch = "wasm32")]
    let (client, url) = {
        let window = web_sys::window().ok_or_else(|| failure("Cannot open the LeftHandDev sign-in page."))?;
        // This page's own origin is the only address it may come back to; an unreadable one is no address at all.
        let origin = window.location().origin().ok().unwrap_or_default();
        let client = pick(config, Some(&origin)).ok_or_else(|| {
            failure("This address is not one LeftHandDev sign-in was set up for. Open D.A.D where you usually do.")
        })?;
        let url = authorize_url(config, client, &state, &nonce, &challenge, prompt);
        (client, url)
    };
    #[cfg(not(target_arch = "wasm32"))]
    let (client, url) = {
        let client = pick(config, None).ok_or_else(|| {
            failure("This server's LeftHandDev sign-in is set up for the browser only. Use the website to sign in.")
        })?;
        let url = authorize_url(config, client, &state, &nonce, &challenge, prompt);
        (client, url)
    };
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::{JsCast, JsValue};
        let window =
            web_sys::window().ok_or_else(|| failure("Cannot open the LeftHandDev sign-in page."))?;
        let open: js_sys::Function = js_sys::Reflect::get(&window, &"dadRauthyStart".into())
            .ok()
            .and_then(|f| f.dyn_into().ok())
            .ok_or_else(|| failure("LeftHandDev sign-in is unavailable."))?;
        if !open
            .call2(&JsValue::NULL, &url.as_str().into(), &state.as_str().into())
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            return Err(failure(
                "Allow pop-ups for D.A.D. and try signing in again.",
            ));
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let (listener, path) = {
        let (port, path) = loopback_target(&client.redirect)
            .ok_or_else(|| failure("This server's LeftHandDev sign-in is set up for the browser only."))?;
        let listener = std::net::TcpListener::bind(("127.0.0.1", port))
            .map_err(|_| failure("Could not open the local LeftHandDev callback port."))?;
        listener
            .set_nonblocking(true)
            .map_err(|_| failure("Could not start the LeftHandDev callback listener."))?;
        crate::platform::open_url(url.as_str());
        (listener, path)
    };
    Ok(Login {
        state,
        verifier,
        nonce,
        redirect: client.redirect.clone(),
        #[cfg(not(target_arch = "wasm32"))]
        listener,
        #[cfg(not(target_arch = "wasm32"))]
        path,
        #[cfg(test)]
        canned: false,
    })
}

fn code(query: &str, state: &str) -> Option<String> {
    let mut current_state = None;
    let mut authorization_code = None;
    for (name, value) in url::form_urlencoded::parse(query.trim_start_matches('?').as_bytes()) {
        match name.as_ref() {
            "state" if current_state.is_none() => current_state = Some(value),
            "code" if authorization_code.is_none() && !value.is_empty() && value.len() <= 2048 => {
                authorization_code = Some(value.into_owned())
            }
            "state" | "code" | "error" => return None,
            _ => {}
        }
    }
    (current_state.as_deref() == Some(state))
        .then_some(authorization_code)
        .flatten()
}

impl Login {
    /// The code, the proof that goes with it, and the redirect URI that brought it back.
    pub async fn finish(self) -> Result<(String, String, String, String), ApiError> {
        #[cfg(test)]
        if self.canned {
            return Ok(("canned-code".into(), self.verifier, self.nonce, self.redirect));
        }
        #[cfg(target_arch = "wasm32")]
        let authorization_code = {
            use wasm_bindgen::{JsCast, JsValue};
            let window =
                web_sys::window().ok_or_else(|| failure("LeftHandDev sign-in is unavailable."))?;
            let wait: js_sys::Function = js_sys::Reflect::get(&window, &"dadRauthyWait".into())
                .ok()
                .and_then(|f| f.dyn_into().ok())
                .ok_or_else(|| failure("LeftHandDev sign-in is unavailable."))?;
            let promise: js_sys::Promise = wait
                .call1(&JsValue::NULL, &self.state.as_str().into())
                .ok()
                .and_then(|p| p.dyn_into().ok())
                .ok_or_else(|| failure("LeftHandDev sign-in is unavailable."))?;
            let result = wasm_bindgen_futures::JsFuture::from(promise)
                .await
                .ok()
                .and_then(|v| v.as_string())
                .ok_or_else(|| failure("LeftHandDev sign-in was closed or timed out."))?;
            code(&result, &self.state)
                .ok_or_else(|| failure("LeftHandDev sign-in did not return a valid callback."))?
        };
        #[cfg(not(target_arch = "wasm32"))]
        let authorization_code = self.receive()?;
        Ok((authorization_code, self.verifier, self.nonce, self.redirect))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn receive(&self) -> Result<String, ApiError> {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            time::{Duration, Instant},
        };
        let prefix = format!("{}?", self.path);
        let until = Instant::now() + Duration::from_secs(180);
        while Instant::now() < until {
            let mut stream = match self.listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(_) => break,
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            let mut line = String::new();
            let received = BufReader::new((&mut stream).take(8192))
                .read_line(&mut line)
                .is_ok();
            let result = if received {
                line.split_ascii_whitespace().nth(1).and_then(|target| {
                    let query = target.strip_prefix(prefix.as_str())?;
                    code(query, &self.state)
                })
            } else {
                None
            };
            let body = if result.is_some() {
                "Return to D.A.D. to finish signing in."
            } else {
                "Invalid sign-in callback."
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                if result.is_some() {
                    "200 OK"
                } else {
                    "400 Bad Request"
                },
                body.len()
            );
            if let Some(result) = result {
                return Ok(result);
            }
        }
        Err(failure("LeftHandDev sign-in timed out. Try again in D.A.D."))
    }
}

#[cfg(test)]
mod tests {
    use super::{Prompt, authorize_url, code, loopback_target, origin_of, pick};
    use crate::share::api::{Rauthy, RauthyClient};

    const HOSTED: &str = "https://dad.lefthanddev.com/account/rauthy/index.html";
    const DEV_WEB: &str = "http://127.0.0.1:8781/account/rauthy/index.html";
    const DESKTOP: &str = "http://127.0.0.1:8796/auth/callback";

    fn client(id: &str, redirect: &str) -> RauthyClient {
        RauthyClient { client_id: id.into(), redirect: redirect.into() }
    }

    /// What a browser is told: the server sends the web clients of this build only.
    fn config() -> Rauthy {
        Rauthy {
            issuer: "https://login.lefthanddev.com/auth/v1".into(),
            clients: vec![client("dad-web", HOSTED), client("dad-web-dev", DEV_WEB)],
        }
    }

    /// What the desktop app is told: the server sends the desktop client of this build only.
    fn desktop_config() -> Rauthy {
        Rauthy { issuer: "https://login.lefthanddev.com/auth/v1".into(), clients: vec![client("dad-desktop", DESKTOP)] }
    }

    /// The whole point: the hosted page signs in with the hosted client, at the production issuer, and comes back to
    /// the address the server has registered for it.
    #[test]
    fn the_hosted_page_builds_the_production_authorization_url_and_its_matching_redirect() {
        let cfg = config();
        let hosted = pick(&cfg, Some("https://dad.lefthanddev.com")).expect("the hosted page uses the hosted client");
        assert_eq!((hosted.client_id.as_str(), hosted.redirect.as_str()), ("dad-web", HOSTED));
        let url = authorize_url(&cfg, hosted, "st", "no", "ch", Prompt::Normal);
        assert_eq!(url.as_str().split('?').next().unwrap(), "https://login.lefthanddev.com/auth/v1/oidc/authorize");
        let pairs: Vec<(String, String)> = url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        let get = |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("response_type").as_deref(), Some("code"));
        assert_eq!(get("client_id").as_deref(), Some("dad-web"));
        assert_eq!(get("redirect_uri").as_deref(), Some(HOSTED), "the URI the server registered, character for character");
        assert_eq!(get("code_challenge_method").as_deref(), Some("S256"));
        assert!(get("prompt").is_none() && get("max_age").is_none(), "an ordinary sign-in does not ask for the credentials again: {pairs:?}");
        assert_eq!((get("state").as_deref(), get("nonce").as_deref(), get("code_challenge").as_deref()), (Some("st"), Some("no"), Some("ch")));
        // The page's own origin chose it: nothing else on that address, and no fallback to a client that would not come back here.
        assert_eq!(pick(&cfg, Some("https://dad.lefthanddev.com:8443")).map(|c| c.client_id.as_str()), None);
        assert_eq!(pick(&cfg, Some("https://evil.example")).map(|c| c.client_id.as_str()), None);
    }

    /// The development page keeps its own client and redirect, unchanged, out of the same answer.
    #[test]
    fn the_development_page_keeps_its_localhost_client_and_redirect() {
        let cfg = config();
        let dev = pick(&cfg, Some("http://127.0.0.1:8781")).expect("the development page");
        assert_eq!((dev.client_id.as_str(), dev.redirect.as_str()), ("dad-web-dev", DEV_WEB));
        let url = authorize_url(&cfg, dev, "st", "no", "ch", Prompt::Fresh);
        let pairs: Vec<(String, String)> = url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        assert!(pairs.contains(&("redirect_uri".into(), DEV_WEB.into())) && pairs.contains(&("client_id".into(), "dad-web-dev".into())));
        assert!(pairs.contains(&("prompt".into(), "login".into())) && pairs.contains(&("max_age".into(), "0".into())), "{pairs:?}");
    }

    /// A desktop app answers on loopback only, so it takes the client it can receive the code on and listens exactly
    /// where that client says.
    #[test]
    fn the_desktop_app_takes_the_client_it_can_answer_on_and_listens_there() {
        let cfg = desktop_config();
        let desktop = pick(&cfg, None).expect("the desktop app");
        assert_eq!((desktop.client_id.as_str(), desktop.redirect.as_str()), ("dad-desktop", DESKTOP));
        assert_eq!(loopback_target(&desktop.redirect), Some((8796, "/auth/callback".into())));
        // An https redirect (or a page's address) is one no desktop app can receive.
        let browser_only = Rauthy { issuer: cfg.issuer.clone(), clients: vec![client("dad-web", HOSTED)] };
        assert!(pick(&browser_only, None).is_none());
        assert_eq!(loopback_target("https://127.0.0.1:8796/auth/callback"), None);
        assert_eq!(loopback_target("http://dad.lefthanddev.com/auth/callback"), None);
        assert_eq!(loopback_target("http://127.0.0.1:8796/auth/callback?code=x"), None);
        assert_eq!(loopback_target("http://127.0.0.1:8796"), Some((8796, "/".into())), "a bare address is the root path");
        assert_eq!(loopback_target("nonsense"), None);
    }

    #[test]
    fn an_origin_is_the_scheme_and_authority() {
        assert_eq!(origin_of(HOSTED).as_deref(), Some("https://dad.lefthanddev.com"));
        assert_eq!(origin_of("HTTP://127.0.0.1:8781/x").as_deref(), Some("http://127.0.0.1:8781"));
        for bad in ["dad.lefthanddev.com/cb", "https://u:p@dad.lefthanddev.com/cb", ""] {
            assert_eq!(origin_of(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn callback_must_match_the_original_sign_in_state() {
        assert_eq!(
            code("?state=expected&code=abc", "expected").as_deref(),
            Some("abc")
        );
        for query in [
            "code=abc",
            "state=wrong&code=abc",
            "state=expected&code=abc&code=def",
            "state=expected&error=access_denied",
        ] {
            assert!(code(query, "expected").is_none());
        }
    }
}
