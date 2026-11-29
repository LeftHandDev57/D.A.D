//! Development OpenID Connect client. Rauthy sees the user's credentials in the system browser.
use super::api::ApiError;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

#[cfg(target_arch = "wasm32")]
const CLIENT: (&str, &str) = ("dad-web-dev", "http://127.0.0.1:8781/account/rauthy/index.html");
#[cfg(not(target_arch = "wasm32"))]
const CLIENT: (&str, &str) = ("dad-desktop-dev", "http://127.0.0.1:8796/auth/callback");

pub fn enabled() -> bool {
    option_env!("DAD_RAUTHY_DEV") == Some("1")
}

fn failure(message: &str) -> ApiError {
    ApiError::BadReply(message.into())
}

fn random() -> Result<String, ApiError> {
    let mut bytes = [0; 32];
    getrandom::getrandom(&mut bytes).map_err(|_| failure("Could not start secure sign-in."))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub struct Login {
    state: String,
    verifier: String,
    nonce: String,
    #[cfg(not(target_arch = "wasm32"))]
    listener: std::net::TcpListener,
}

pub fn begin() -> Result<Login, ApiError> {
    let state = random()?;
    let verifier = random()?;
    let nonce = random()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut url = url::Url::parse("https://login.lefthanddev.com/auth/v1/oidc/authorize").unwrap();
    url.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("client_id", CLIENT.0),
        ("redirect_uri", CLIENT.1),
        ("scope", "openid profile email"),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]);
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::{JsCast, JsValue};
        let window =
            web_sys::window().ok_or_else(|| failure("Cannot open the Rauthy sign-in page."))?;
        if window.location().origin().ok().as_deref() != Some("http://127.0.0.1:8781") {
            return Err(failure(
                "Open the development app at http://127.0.0.1:8781 to use Rauthy.",
            ));
        }
        let open: js_sys::Function = js_sys::Reflect::get(&window, &"dadRauthyStart".into())
            .ok()
            .and_then(|f| f.dyn_into().ok())
            .ok_or_else(|| failure("Rauthy sign-in is unavailable."))?;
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
    let listener = {
        let listener = std::net::TcpListener::bind("127.0.0.1:8796")
            .map_err(|_| failure("Could not open the local Rauthy callback port."))?;
        listener
            .set_nonblocking(true)
            .map_err(|_| failure("Could not start the Rauthy callback listener."))?;
        crate::platform::open_url(url.as_str());
        listener
    };
    Ok(Login {
        state,
        verifier,
        nonce,
        #[cfg(not(target_arch = "wasm32"))]
        listener,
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
    pub async fn finish(self) -> Result<(String, String, String), ApiError> {
        #[cfg(target_arch = "wasm32")]
        let authorization_code = {
            use wasm_bindgen::{JsCast, JsValue};
            let window =
                web_sys::window().ok_or_else(|| failure("Rauthy sign-in is unavailable."))?;
            let wait: js_sys::Function = js_sys::Reflect::get(&window, &"dadRauthyWait".into())
                .ok()
                .and_then(|f| f.dyn_into().ok())
                .ok_or_else(|| failure("Rauthy sign-in is unavailable."))?;
            let promise: js_sys::Promise = wait
                .call1(&JsValue::NULL, &self.state.as_str().into())
                .ok()
                .and_then(|p| p.dyn_into().ok())
                .ok_or_else(|| failure("Rauthy sign-in is unavailable."))?;
            let result = wasm_bindgen_futures::JsFuture::from(promise)
                .await
                .ok()
                .and_then(|v| v.as_string())
                .ok_or_else(|| failure("Rauthy sign-in was closed or timed out."))?;
            code(&result, &self.state)
                .ok_or_else(|| failure("Rauthy sign-in did not return a valid callback."))?
        };
        #[cfg(not(target_arch = "wasm32"))]
        let authorization_code = self.receive()?;
        Ok((authorization_code, self.verifier, self.nonce))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn receive(&self) -> Result<String, ApiError> {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            time::{Duration, Instant},
        };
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
                    let query = target.strip_prefix("/auth/callback?")?;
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
        Err(failure("Rauthy sign-in timed out. Try again in D.A.D."))
    }
}

#[cfg(test)]
mod tests {
    use super::code;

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
