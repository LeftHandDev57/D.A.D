//! Sign-in from the teacher's own Chrome. Google refuses to sign in inside a browser another
//! program drives, so the ebook browser can't do "Sign in with Google". Instead the teacher signs
//! in to the site in their own Chrome, and D.A.D copies that one site's cookies (and no others)
//! into its browser.
//!
//! Chrome locks its saved cookies with a key it keeps in the system keyring (GNOME Keyring or
//! KWallet on Linux, the Keychain on macOS, DPAPI on Windows). D.A.D never reads that key: it gives
//! a copy of the cookie file to a hidden Chrome of the same kind, which unlocks it the way Chrome
//! always does, hands back the site's cookies, and the copy is deleted.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use super::chrome::{Chrome, find_executable};

/// One profile of the teacher's Chrome ("Work", shuff@example.org).
#[derive(Clone, Debug, PartialEq)]
pub struct ChromeProfile {
    /// The profile's folder name, "Default" or "Profile 1".
    pub directory: String,
    pub name: String,
    pub email: String,
    root: PathBuf,
}

impl ChromeProfile {
    pub fn label(&self) -> String {
        if self.email.is_empty() || self.email == self.name { self.name.clone() } else { format!("{} ({})", self.name, self.email) }
    }

    fn cookie_file(&self) -> Option<PathBuf> {
        let dir = self.root.join(&self.directory);
        [dir.join("Network").join("Cookies"), dir.join("Cookies")].into_iter().find(|path| path.is_file())
    }

    /// About how many cookies the profile holds for `site`. Cookie hosts are stored as plain text,
    /// so this counts them without unlocking anything. A sign-in adds cookies, so the profile with
    /// the most is the likely one signed in (a cookie-banner answer alone is one or two).
    pub fn cookies_for(&self, site: &str) -> usize {
        let Some(bytes) = self.cookie_file().and_then(|path| std::fs::read(path).ok()) else { return 0 };
        if site.is_empty() { return 0; }
        bytes.windows(site.len()).filter(|window| *window == site.as_bytes()).count()
    }

    /// Opens `url` in this profile of the teacher's own Chrome (a new tab when Chrome is open).
    pub fn open(&self, url: &str) -> Result<(), String> {
        let exe = find_executable().ok_or("Chrome isn't installed on this computer.")?;
        Command::new(exe).arg(format!("--profile-directory={}", self.directory)).arg(url)
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
            .spawn().map(|_| ()).map_err(|error| format!("Could not open Chrome: {error}"))
    }
}

/// The user-data folder of the browser D.A.D runs. Only that browser can unlock its own cookies.
fn user_data_root() -> Option<PathBuf> {
    let exe = find_executable()?.to_string_lossy().to_lowercase();
    let kind = if exe.contains("edge") { "edge" } else if exe.contains("chromium") { "chromium" } else { "chrome" };
    let home = PathBuf::from(std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?);
    Some(if cfg!(target_os = "macos") {
        let support = home.join("Library/Application Support");
        match kind { "edge" => support.join("Microsoft Edge"), "chromium" => support.join("Chromium"), _ => support.join("Google/Chrome") }
    } else if cfg!(windows) {
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        match kind { "edge" => local.join(r"Microsoft\Edge\User Data"), "chromium" => local.join(r"Chromium\User Data"), _ => local.join(r"Google\Chrome\User Data") }
    } else {
        let config = std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
        match kind { "edge" => config.join("microsoft-edge"), "chromium" => config.join("chromium"), _ => config.join("google-chrome") }
    })
}

/// The profile most likely signed in to `site`: the most cookies for it, else the last one used.
pub fn likely_profile<'a>(profiles: &'a [ChromeProfile], site: &str) -> Option<&'a ChromeProfile> {
    profiles.iter().rev().max_by_key(|profile| profile.cookies_for(site))
}

/// The profiles of the teacher's Chrome that hold cookies, the last one used first.
pub fn profiles() -> Vec<ChromeProfile> {
    user_data_root().map(|root| profiles_in(&root)).unwrap_or_default()
}

fn profiles_in(root: &Path) -> Vec<ChromeProfile> {
    let Some(state) = std::fs::read_to_string(root.join("Local State")).ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok()) else { return Vec::new() };
    let last_used = state["profile"]["last_used"].as_str().unwrap_or("Default").to_string();
    let mut list: Vec<ChromeProfile> = state["profile"]["info_cache"].as_object().into_iter().flatten()
        .map(|(directory, info)| ChromeProfile {
            directory: directory.clone(),
            name: info["name"].as_str().unwrap_or(directory).to_string(),
            email: info["user_name"].as_str().unwrap_or_default().to_string(),
            root: root.to_path_buf(),
        })
        .filter(|profile| profile.cookie_file().is_some())
        .collect();
    list.sort_by_key(|profile| (profile.directory != last_used, profile.directory.clone()));
    list
}

/// The site a host belongs to, the part cookies are shared across: "sso.cpm.org" is "cpm.org",
/// "login.example.co.uk" is "example.co.uk".
pub fn site(host: &str) -> String {
    let host = host.trim_start_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').filter(|label| !label.is_empty()).collect();
    let n = labels.len();
    if n <= 2 || host.parse::<std::net::IpAddr>().is_ok() { return host; }
    let country_second_level = labels[n - 1].len() == 2
        && matches!(labels[n - 2], "co" | "com" | "ac" | "org" | "net" | "edu" | "gov" | "k12");
    labels[n - if country_second_level { 3 } else { 2 }..].join(".")
}

fn belongs_to(domain: &str, sites: &[String]) -> bool {
    let domain = domain.trim_start_matches('.').to_ascii_lowercase();
    sites.iter().any(|site| domain == *site || domain.ends_with(&format!(".{site}")))
}

/// A cookie as Chrome reported it, cut to what `Network.setCookies` accepts. Partitioned
/// (third-party) cookies are left behind: set unpartitioned they would mean something else.
fn cookie_param(cookie: &Value, sites: &[String]) -> Option<Value> {
    if !belongs_to(cookie["domain"].as_str()?, sites) || !cookie["partitionKey"].is_null() { return None; }
    let mut param = json!({
        "name": cookie["name"], "value": cookie["value"], "domain": cookie["domain"], "path": cookie["path"],
        "secure": cookie["secure"], "httpOnly": cookie["httpOnly"],
    });
    if let Some(same_site) = cookie["sameSite"].as_str() { param["sameSite"] = json!(same_site); }
    if cookie["session"] != json!(true) && let Some(expires) = cookie["expires"].as_f64().filter(|e| *e > 0.0) {
        param["expires"] = json!(expires);
    }
    Some(param)
}

/// The cookies of `sites` in a Chrome profile, unlocked by a hidden Chrome reading a copy of the
/// profile's cookie file. The copy is deleted when this returns.
pub fn read_site_cookies(profile: &ChromeProfile, sites: &[String]) -> Result<Vec<Value>, String> {
    let cookies = read_with(profile, sites, None)?;
    // Chrome picks the Linux keyring from the desktop session (KDE_SESSION_VERSION and the like).
    // Started without those, it can't unlock anything, so name each keyring in turn.
    if !cfg!(target_os = "linux") || !cookies.is_empty() || sites.iter().all(|site| profile.cookies_for(site) == 0) {
        return Ok(cookies);
    }
    for store in ["kwallet6", "kwallet5", "gnome-libsecret"] {
        let cookies = read_with(profile, sites, Some(store))?;
        if !cookies.is_empty() { return Ok(cookies); }
    }
    Ok(Vec::new())
}

fn read_with(profile: &ChromeProfile, sites: &[String], password_store: Option<&str>) -> Result<Vec<Value>, String> {
    let source = profile.cookie_file().ok_or("This Chrome profile has no saved cookies yet. Sign in there first.")?;
    let copy = tempfile::Builder::new().prefix("dad-chrome-import-").tempdir()
        .map_err(|error| format!("Could not make a folder for the import: {error}"))?;
    let relative = source.strip_prefix(profile.root.join(&profile.directory)).map_err(|_| "Chrome's cookie file is in an unexpected place.")?;
    let target = copy.path().join("Default").join(relative);
    std::fs::create_dir_all(target.parent().unwrap_or(copy.path())).map_err(|error| format!("Could not make a folder for the import: {error}"))?;
    // The key that unlocks the cookies is named in Local State (on Windows it is stored there).
    std::fs::copy(profile.root.join("Local State"), copy.path().join("Local State"))
        .and_then(|_| std::fs::copy(&source, &target))
        .map_err(|_| "Could not read Chrome's cookies. Close Chrome, then import again.")?;
    let chrome = match password_store {
        Some(store) => Chrome::launch_with_password_store(copy.path(), store)?,
        None => Chrome::launch(copy.path(), true)?,
    };
    let cookies = chrome.tab().and_then(|mut tab| tab.call("Network.getAllCookies", json!({})));
    chrome.close();
    let cookies = cookies?;
    Ok(cookies["cookies"].as_array().into_iter().flatten().filter_map(|cookie| cookie_param(cookie, sites)).collect())
}

/// Puts the cookies into one of D.A.D's own browsers.
pub fn set_cookies(tab: &super::livecdp::LiveTab, cookies: &[Value]) -> Result<(), String> {
    tab.call("Network.setCookies", json!({"cookies": cookies})).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_belongs_to_its_site() {
        assert_eq!(site("sso.cpm.org"), "cpm.org");
        assert_eq!(site(".cpm.org"), "cpm.org");
        assert_eq!(site("ebooks.cpm.org"), "cpm.org");
        assert_eq!(site("cpm.org"), "cpm.org");
        assert_eq!(site("login.example.co.uk"), "example.co.uk");
        assert_eq!(site("127.0.0.1"), "127.0.0.1");
        let sites = ["cpm.org".to_string()];
        assert!(belongs_to(".cpm.org", &sites) && belongs_to("sso.cpm.org", &sites));
        assert!(!belongs_to("notcpm.org", &sites) && !belongs_to("accounts.google.com", &sites));
    }

    #[test]
    fn only_the_sites_first_party_cookies_are_imported() {
        let sites = ["cpm.org".to_string()];
        let session = json!({"name": "a", "value": "1", "domain": ".cpm.org", "path": "/", "secure": true,
            "httpOnly": true, "sameSite": "Lax", "session": true, "expires": -1, "size": 2, "priority": "Medium"});
        let param = cookie_param(&session, &sites).unwrap();
        assert_eq!(param["domain"], ".cpm.org");
        assert!(param.get("expires").is_none() && param.get("size").is_none() && param.get("priority").is_none());
        let lasting = json!({"name": "b", "value": "2", "domain": "sso.cpm.org", "path": "/", "secure": true,
            "httpOnly": false, "session": false, "expires": 1_900_000_000.0});
        assert_eq!(cookie_param(&lasting, &sites).unwrap()["expires"], 1_900_000_000.0);
        let other = json!({"name": "c", "value": "3", "domain": ".google.com", "path": "/"});
        assert!(cookie_param(&other, &sites).is_none());
        let partitioned = json!({"name": "d", "value": "4", "domain": ".cpm.org", "path": "/", "partitionKey": {"topLevelSite": "https://x.org"}});
        assert!(cookie_param(&partitioned, &sites).is_none());
    }

    #[test]
    fn profiles_come_from_local_state_with_the_last_used_first() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("Local State"), r#"{"profile":{"last_used":"Profile 1","info_cache":{
            "Default":{"name":"Personal","user_name":"me@example.org"},
            "Profile 1":{"name":"Work","user_name":"me@school.example"},
            "Profile 2":{"name":"Empty","user_name":""}}}}"#).unwrap();
        for dir in ["Default", "Profile 1"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        std::fs::write(root.path().join("Default/Cookies"), b"..host sso.cpm.org..").unwrap();
        std::fs::create_dir_all(root.path().join("Profile 1/Network")).unwrap();
        std::fs::write(root.path().join("Profile 1/Network/Cookies"), b"..accounts.google.com..").unwrap();
        let list = profiles_in(root.path());
        assert_eq!(list.iter().map(|p| p.directory.as_str()).collect::<Vec<_>>(), ["Profile 1", "Default"]);
        assert_eq!(list[0].label(), "Work (me@school.example)");
        assert_eq!((list[1].cookies_for("cpm.org"), list[0].cookies_for("cpm.org")), (1, 0));
        assert_eq!(likely_profile(&list, "cpm.org").unwrap().directory, "Default");
        assert_eq!(likely_profile(&list, "nowhere.example").unwrap().directory, "Profile 1", "no cookies: the last used");
    }

    #[test]
    #[ignore = "reads the real Chrome of this computer; prints cookie names only"]
    fn imports_a_real_sign_in() {
        let sites = [std::env::var("DAD_IMPORT_SITE").unwrap_or_else(|_| "cpm.org".into())];
        let list = profiles();
        let profile = likely_profile(&list, &sites[0]).expect("a Chrome profile").clone();
        let cookies = read_site_cookies(&profile, &sites).unwrap();
        println!("{} from {}: {:?}", cookies.len(), profile.label(), cookies.iter().map(|c| c["name"].as_str().unwrap_or("")).collect::<Vec<_>>());
        assert!(!cookies.is_empty());
    }
}
