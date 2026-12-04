//! Adding a question to MyOpenMath in a real browser: check the sign-in (typing a saved password
//! when the teacher stored one), list the teacher's courses and assessments, open the assessment's
//! Add New Question editor, fill every box, tick "Uses random variables" for the worked solution,
//! and press Save when the teacher chose that. Otherwise the filled editor is left for them.
//!
//! The steps follow MyOpenMath's pages as read on 2026-11-21: the home page lists taught courses
//! (each has a "Transfer ownership" link), a course page links its assessments as
//! `../assess2/?cid=&aid=`, and an assessment's Add New Question is
//! `course/moddataset.php?aid=&cid=&from=addq2`, whose Save buttons are plain buttons labelled Save.
//! The password lives in the OS keychain and only ever goes into the sign-in form.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::chrome::Tab;
use super::MomQuestion;

pub const MOM: &str = "https://www.myopenmath.com";
const KEYRING_SERVICE: &str = "dad-myopenmath";

/// What the steps need from a browser tab (the real one is [`Tab`]; tests use a fake).
pub trait Page {
    fn navigate(&mut self, url: &str) -> Result<(), String>;
    fn eval(&mut self, js: &str) -> Result<Value, String>;
    fn wait_for(&mut self, cond: &str, limit: Duration) -> Result<bool, String>;
    fn url(&mut self) -> String;
    fn click_save(&mut self, js: &str, stop: &std::sync::atomic::AtomicBool) -> Result<Option<Value>, String> {
        if stop.swap(false, std::sync::atomic::Ordering::AcqRel) { return Ok(None); }
        self.eval(js).map(Some)
    }
}

impl Page for Tab {
    fn navigate(&mut self, url: &str) -> Result<(), String> { Tab::navigate(self, url) }
    fn eval(&mut self, js: &str) -> Result<Value, String> { Tab::eval(self, js) }
    fn wait_for(&mut self, cond: &str, limit: Duration) -> Result<bool, String> { Tab::wait_for(self, cond, limit) }
    fn url(&mut self) -> String { Tab::url(self) }
}

impl Page for super::livecdp::LiveTab {
    fn navigate(&mut self, url: &str) -> Result<(), String> { super::livecdp::LiveTab::navigate(self, url) }
    fn eval(&mut self, js: &str) -> Result<Value, String> { super::livecdp::LiveTab::eval(self, js) }
    fn wait_for(&mut self, cond: &str, limit: Duration) -> Result<bool, String> { super::livecdp::LiveTab::wait_for(self, cond, limit) }
    fn url(&mut self) -> String { super::livecdp::LiveTab::url(self) }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Course { pub id: u64, pub name: String }

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Assessment { pub id: u64, pub name: String }

/// How an add ended.
#[derive(Debug, PartialEq)]
pub enum Added {
    Saved(Publication),
    SavedToSet(Publication, String),
    Filled,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Publication {
    pub course: u64,
    pub assessment: u64,
    pub question: u64,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub enum PublishState {
    ReadyToSave,
    AwaitingConfirmation,
    SavedToSet(Publication),
    Attached(Publication),
}

/// Set by the teacher's "Stop adding": the add stops at the last safe point, just before
/// MyOpenMath's Save is clicked. After that click the question stays, and the receipt says where.
pub static STOP_BEFORE_SAVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How long a publish waits just before Save. With a saved login the whole add takes 1-2 s, so
/// without this pause a press of "Stop adding" nearly always arrives after Save. Long enough to read
/// the countdown and press Stop; short enough not to feel like a stall.
pub const SAVE_HOLD: Duration = Duration::from_millis(2500);

/// How often the hold looks for a press of Stop.
const HOLD_TICK: Duration = Duration::from_millis(50);

/// What the countdown line starts with; the window shows lines that start this way more boldly.
pub const HOLD_LINE: &str = "Adding it to MyOpenMath in ";

/// True for a progress line written by the pause before Save.
pub fn is_save_hold(line: &str) -> bool { line.starts_with(HOLD_LINE) }

/// Waits up to `hold` for Stop, saying how long is left once a second. True when Stop was pressed
/// (the press is consumed). A zero `hold` only checks once.
fn held_for_stop(hold: Duration, stop: &std::sync::atomic::AtomicBool, log: &mut impl FnMut(&str)) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    let start = std::time::Instant::now();
    let mut said = u64::MAX;
    loop {
        if stop.swap(false, SeqCst) { return true; }
        let left = hold.saturating_sub(start.elapsed());
        if left.is_zero() { return false; }
        let secs = left.as_secs() + u64::from(left.subsec_nanos() > 0);
        if secs != said {
            said = secs;
            log(&format!("{HOLD_LINE}{secs}… Press Stop adding to cancel."));
        }
        std::thread::sleep(HOLD_TICK.min(left));
    }
}

/// Keep the state on disk before each remote change so a retry can reconcile the same question.
pub fn publish_question(
    p: &mut impl Page, cid: u64, aid: u64, q: &MomQuestion, key: &str, log: &mut impl FnMut(&str),
    stop: &std::sync::atomic::AtomicBool,
) -> Result<Added, String> {
    publish_question_with_points(p, cid, aid, q, None, key, log, stop)
}

/// [`publish_question`] that also makes the assessment's default points per question `points_each`
/// before the question is saved (see [`ensure_default_points`]). The points step is idempotent, so a
/// retry after a stop or a failed save reconciles it again; a question already saved to the set and
/// only waiting to be attached does not touch the points (they were set before it was saved).
#[allow(clippy::too_many_arguments)]
pub fn publish_question_with_points(
    p: &mut impl Page, cid: u64, aid: u64, q: &MomQuestion, points_each: Option<f32>, key: &str,
    log: &mut impl FnMut(&str), stop: &std::sync::atomic::AtomicBool,
) -> Result<Added, String> {
    let receipt_path = crate::store::store_dir().join(key);
    let lock_path = receipt_path.with_extension("lock");
    let lock_dir = lock_path.parent().ok_or("Invalid publication record path.")?;
    let lock = (|| {
        std::fs::create_dir_all(lock_dir)?;
        std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&lock_path)
    })().map_err(|e| format!("Could not open the publication lock: {e}"))?;
    lock.try_lock().map_err(|e| format!("This publication could not be locked: {e}"))?;

    let record = |state| crate::store::save_json(key, &state)
        .map_err(|e| format!("Could not record publication status: {e}"));
    let save = |p: &mut _, log: &mut _| add_question_with_points(p, cid, aid, q, points_each, true, log, &record, SAVE_HOLD, stop);
    let result = match std::fs::read(&receipt_path) {
        Ok(bytes) => match serde_json::from_slice::<PublishState>(&bytes) {
            Ok(PublishState::Attached(publication)) if publication.course == cid && publication.assessment == aid => {
                return Ok(Added::Saved(publication));
            }
            Ok(PublishState::SavedToSet(publication)) if publication.course == cid && publication.assessment == aid => {
                resume_attachment(p, publication, log)
            }
            Ok(PublishState::ReadyToSave) => save(p, log)?,
            _ => return Err("The previous save could not be confirmed. Check your MyOpenMath question set before publishing again.".into()),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => save(p, log)?,
        Err(error) => return Err(format!("Could not read the previous publication status. Nothing was saved: {error}")),
    };
    if let Added::Saved(publication) = &result {
        record(PublishState::Attached(*publication))?;
    }
    Ok(result)
}

const SIGNED_IN: &str = r#"location.origin === "https://www.myopenmath.com" && !!document.querySelector('a[href*="action=logout"]')"#;

/// Whether this browser is signed in to MyOpenMath (opens the home page).
pub fn signed_in(p: &mut impl Page) -> Result<bool, String> {
    p.navigate(&format!("{MOM}/index.php"))?;
    session_ready(p)
}

/// Waits, without leaving the page, until the teacher has signed in in the window.
pub fn wait_signed_in(p: &mut impl Page, limit: Duration) -> Result<bool, String> {
    p.wait_for(SIGNED_IN, limit)
}

pub fn session_ready(p: &mut impl Page) -> Result<bool, String> {
    Ok(p.eval(SIGNED_IN)? == Value::Bool(true))
}

/// Ends the session through MyOpenMath's own logout link on the home page.
pub fn sign_out(p: &mut impl Page) -> Result<(), String> {
    if signed_in(p)? {
        let link = p.eval(r#"document.querySelector('a[href*="action=logout"]')?.href"#)?;
        let url = link.as_str().and_then(|href| url::Url::parse(href).ok()).filter(|url| {
            url.origin().ascii_serialization() == MOM
                && url.query_pairs().any(|(key, value)| key == "action" && value == "logout")
        }).ok_or("MyOpenMath’s sign-out link could not be verified.")?;
        p.navigate(url.as_str())?;
        p.navigate(&format!("{MOM}/index.php"))?;
    }
    let signed_out = format!(
        r#"location.origin === '{MOM}' && !!document.querySelector('form input[autocomplete="current-password"]')"#
    );
    if p.eval(&signed_out)? != Value::Bool(true) {
        return Err("Could not confirm sign-out. Check the MyOpenMath page.".into());
    }
    Ok(())
}

/// Types the saved username and password into MyOpenMath's sign-in form and submits it; true when
/// that signed in. The values are passed as JSON strings into the page and never logged.
pub fn sign_in_with(p: &mut impl Page, username: &str, password: &str) -> Result<bool, String> {
    p.navigate(&format!("{MOM}/index.php"))?;
    let js = format!(
        "(() => {{ if (location.origin !== '{MOM}') return false; const u = document.querySelector('input[name=username], #username'); \
           const w = document.querySelector('input[type=password]'); const f = w?.form; \
           if (!u || !f || u.form !== f || new URL(f.action).origin !== '{MOM}') return false; \
           const b = f.querySelector('input[type=submit], button[type=submit]'); \
           if (b?.hasAttribute('formaction') && new URL(b.formAction).origin !== '{MOM}') return false; \
           const set = (el, v) => {{ el.focus(); el.value = v; el.dispatchEvent(new Event('input', {{bubbles: true}})); }}; \
           set(u, {}); set(w, {}); \
           if (new URL(f.action).origin !== '{MOM}' || (b?.hasAttribute('formaction') && new URL(b.formAction).origin !== '{MOM}')) return false; \n           if (b) b.click(); else f.submit(); return true; }})()",
        json!(username), json!(password));
    if p.eval(&js).map_err(|_| "Could not enter the saved MyOpenMath login.")? != Value::Bool(true) {
        return Ok(false);
    }
    p.wait_for(SIGNED_IN, Duration::from_secs(20))
}

/// The courses this teacher teaches, from the home page.
pub fn courses(p: &mut impl Page) -> Result<Vec<Course>, String> {
    p.navigate(&format!("{MOM}/index.php"))?;
    let v = p.eval(
        "(() => { const taught = new Set([...document.querySelectorAll('a[href*=\"transfercourse.php\"]')]\
           .map(a => (a.getAttribute('href').match(/[?&]id=(\\d+)/) || [])[1]).filter(Boolean)); const seen = new Set(); \
           return [...document.querySelectorAll('a[href*=\"course/course.php\"]')].map(a => { \
             const id = (a.getAttribute('href').match(/[?&]cid=(\\d+)/) || [])[1]; return {id, name: a.textContent.trim()}; }) \
           .filter(c => c.id && taught.has(c.id) && c.name && !seen.has(c.id) && seen.add(c.id)).map(c => ({id: +c.id, name: c.name})); })()")?;
    serde_json::from_value(v).map_err(|e| format!("Could not read the course list: {e}"))
}

/// A course's assessments, from its course page.
pub fn assessments(p: &mut impl Page, cid: u64) -> Result<Vec<Assessment>, String> {
    p.navigate(&format!("{MOM}/course/course.php?folder=0&cid={cid}"))?;
    let course = url::Url::parse(&p.url()).ok();
    if !course.is_some_and(|url| {
        url.origin().ascii_serialization() == MOM
            && url.path() == "/course/course.php"
            && number_param(&url, "cid") == Some(cid)
    }) {
        return Err("MyOpenMath did not open the selected course. Check that you are still signed in.".into());
    }
    let v = p.eval(
        "(() => { const seen = new Set(); return [...document.querySelectorAll('a[href*=\"assess2/?cid=\"]')].map(a => { \
           const id = (a.getAttribute('href').match(/[?&]aid=(\\d+)/) || [])[1]; return {id, name: a.textContent.trim()}; }) \
           .filter(x => x.id && x.name && !seen.has(x.id) && seen.add(x.id)).map(x => ({id: +x.id, name: x.name})); })()")?;
    serde_json::from_value(v).map_err(|e| format!("Could not read the assessments: {e}"))
}

/// The editor's fields for `q`, as the fill script takes them.
pub fn package(q: &MomQuestion) -> Value {
    json!({
        "description": q.name, "qtype": q.qtype.trim(), "control": q.common_control_field(),
        "qtext": q.qtext, "solution": q.detailed_solution_field(),
    })
}

/// Fills MyOpenMath's question editor from a package (the bookmarklet's logic): the type through
/// its own menu, each code box through its CodeMirror editor when there is one, and "Uses random
/// variables" when there is a worked solution. Returns what it could not find.
const FILL_JS: &str = "(q => { const missing = []; \
  const set = (id, v) => { const el = document.getElementById(id); if (!el) { missing.push(id); return; } \
    if (window.tinymce?.get(id)) { if (typeof window.toggleeditor !== 'function') { missing.push(id); return; } window.toggleeditor(id); if (window.tinymce.get(id)) { missing.push(id); return; } } \
    const w = el.nextElementSibling, cm = w && w.CodeMirror; \
    if (cm) { cm.setValue(v); if (cm.save) cm.save(); } \
    else { el.value = v; el.dispatchEvent(new Event('input', {bubbles: true})); el.dispatchEvent(new Event('change', {bubbles: true})); } \
    const normalize = s => s.replace(/\\r\\n/g, '\\n'); if (normalize(el.value) !== normalize(v)) missing.push(id); }; \
  const a = [...document.querySelectorAll('a[data-sn]')].find(el => el.dataset.sn === q.qtype); \
  if (a) a.click(); if (document.getElementById('qtype')?.value !== q.qtype) missing.push('qtype'); \
  set('description', q.description || ''); set('control', q.control || ''); set('qtext', q.qtext || ''); \
  if (q.solution) { set('solution', q.solution); const r = document.querySelector('input[name=\"usesrand\"]'); if (r && !r.checked) r.click(); if (!r?.checked) missing.push('usesrand'); } \
  return missing; })";

/// Opens the assessment's Add New Question editor, fills it, and saves it when `save`.
pub fn add_question(p: &mut impl Page, cid: u64, aid: u64, q: &MomQuestion, save: bool, log: &mut impl FnMut(&str)) -> Result<Added, String> {
    add_question_recorded(p, cid, aid, q, save, log, |_| Ok(()))
}

/// The in-app editor preview keeps Save disabled. Publishing opens a fresh editor.
pub fn preview_question(
    p: &mut impl Page, cid: u64, aid: u64, q: &MomQuestion, log: &mut impl FnMut(&str),
) -> Result<Added, String> {
    let filled = add_question(p, cid, aid, q, false, log)?;
    let locked = p.eval(&format!(r#"(() => {{
        const url = new URL(location.href);
        if (url.origin !== '{MOM}' || url.pathname !== '/course/moddataset.php'
            || url.searchParams.get('cid') !== '{cid}' || url.searchParams.get('aid') !== '{aid}') return false;
        const form = document.getElementById('control')?.form;
        if (!form) return false;
        form.addEventListener('submit', event => event.preventDefault(), true);
        for (const element of form.querySelectorAll('button, input[type=submit], input[type=image]')) {{
            if (element.type === 'submit' || element.type === 'image' ||
                element.textContent.trim() === 'Save' || element.classList.contains('quickSaveButton')) {{
                element.disabled = true;
            }}
        }}
        return true;
    }})()"#))?;
    if locked != Value::Bool(true) {
        return Err("The editor changed before D.A.D could prepare its preview. Return to transfer and try again.".into());
    }
    Ok(filled)
}

/// [`add_question_gated`] without the pause, for callers that have no Stop button to press.
pub fn add_question_recorded(
    p: &mut impl Page, cid: u64, aid: u64, q: &MomQuestion, save: bool,
    log: &mut impl FnMut(&str), record: impl FnMut(PublishState) -> Result<(), String>,
) -> Result<Added, String> {
    add_question_gated(p, cid, aid, q, save, log, record, Duration::ZERO, &STOP_BEFORE_SAVE)
}

/// Fills the editor and, when `save`, waits `hold` just before Save so the teacher can press Stop
/// (setting `stop`), then clicks Save. A Stop seen at any point up to the click saves nothing.
pub fn add_question_gated(
    p: &mut impl Page, cid: u64, aid: u64, q: &MomQuestion, save: bool,
    log: &mut impl FnMut(&str), mut record: impl FnMut(PublishState) -> Result<(), String>,
    hold: Duration, stop: &std::sync::atomic::AtomicBool,
) -> Result<Added, String> {
    if q.name.trim().is_empty() || q.name.chars().count() > 254 {
        return Err("Give this question a description of 1 to 254 characters before opening it in MyOpenMath.".into());
    }
    log("Opening the question editor in MyOpenMath…");
    p.navigate(&format!("{MOM}/course/moddataset.php?aid={aid}&cid={cid}&from=addq2"))?;
    if !p.wait_for("!!document.getElementById('control') && !!document.getElementById('qtext')", Duration::from_secs(20))? {
        return Err("MyOpenMath's question editor didn't open. Are you still signed in?".into());
    }
    if !matches_destination(&p.url(), "/course/moddataset.php", cid, aid) {
        return Err("MyOpenMath did not open the selected assessment's editor.".into());
    }
    log("Filling in the question…");
    let missing = p.eval(&format!("{FILL_JS}({})", package(q)))?;
    if !missing.as_array().is_some_and(Vec::is_empty) {
        return Err(format!("Some boxes weren't found in MyOpenMath's editor: {missing}"));
    }
    if !save {
        log("The editor is filled. Nothing was saved or added.");
        return Ok(Added::Filled);
    }
    if !matches_destination(&p.url(), "/course/moddataset.php", cid, aid) {
        return Err("The editor is no longer open for the selected assessment. Nothing was saved.".into());
    }
    // The live editor changes Save from type=submit to type=button when its script wires up form validation.
    let button = "[...(document.getElementById('control')?.form?.querySelectorAll('button') ?? [])].find(b => b.form === document.getElementById('control').form && b.textContent.trim() === 'Save' && !b.disabled && b.getClientRects().length > 0)";
    if p.eval(&format!("!!({button})"))? != Value::Bool(true) {
        return Err("Couldn't find MyOpenMath's Save button. Nothing was saved automatically.".into());
    }
    // The last safe point: the editor is filled and Save is found, nothing is saved yet.
    if held_for_stop(hold, stop, log) {
        return Err("Stopped before saving. Nothing was added to MyOpenMath.".into());
    }
    log("Saving to the MyOpenMath question set…");
    record(PublishState::AwaitingConfirmation)?;
    let clicked = p.click_save(&format!(
        "(() => {{ const url = new URL(location.href); if (url.origin !== '{MOM}' || url.pathname !== '/course/moddataset.php' || url.searchParams.get('cid') !== '{cid}' || url.searchParams.get('aid') !== '{aid}') return false; const b = {button}; if (b) b.click(); return !!b; }})()"
    ), stop)?;
    let Some(clicked) = clicked else {
        record(PublishState::ReadyToSave)?;
        return Err("Stopped before saving. Nothing was added to MyOpenMath.".into());
    };
    if clicked == Value::Bool(false) {
        record(PublishState::ReadyToSave)?;
        return Err("Save was not clicked. You can try publishing again.".into());
    }
    if clicked != Value::Bool(true) {
        return Err("MyOpenMath did not confirm the Save click. Check your question set before publishing again.".into());
    }
    if !p.wait_for(SAVED, Duration::from_secs(30))? {
        return Err("MyOpenMath did not confirm the save. Check your question set before publishing again.".into());
    }
    let publication = saved_publication(p)?;
    if publication.course != cid || publication.assessment != aid {
        return Err(format!("MyOpenMath returned a different destination for question {}. Nothing was attached.", publication.question));
    }
    record(PublishState::SavedToSet(publication))?;
    Ok(resume_attachment(p, publication, log))
}

const SAVED: &str = "!!document.querySelector('a[href*=\"usedef=true\"]')";

fn matches_destination(raw: &str, path: &str, course: u64, assessment: u64) -> bool {
    let Ok(url) = url::Url::parse(raw) else { return false };
    url.origin().ascii_serialization() == MOM && url.path() == path
        && number_param(&url, "cid") == Some(course) && number_param(&url, "aid") == Some(assessment)
}

fn number_param(url: &url::Url, key: &str) -> Option<u64> {
    let mut values = url.query_pairs().filter(|(name, _)| name == key);
    let value: u64 = values.next()?.1.parse().ok()?;
    (value > 0 && values.next().is_none()).then_some(value)
}

fn saved_publication(p: &mut impl Page) -> Result<Publication, String> {
    let href = p.eval("(() => { const a = document.querySelector('a[href*=\"usedef=true\"]'); return a ? a.href : null; })()")?;
    let url = href.as_str().and_then(|href| url::Url::parse(href).ok());
    let publication = url.as_ref().filter(|url| {
        url.origin().ascii_serialization() == MOM
            && url.path() == "/course/modquestion2.php"
            && url.query_pairs().any(|(key, value)| key == "usedef" && value == "true")
    }).and_then(|url| Some(Publication {
        course: number_param(url, "cid")?,
        assessment: number_param(url, "aid")?,
        question: number_param(url, "qsetid")?,
    }));
    publication.ok_or_else(|| "MyOpenMath did not return a valid saved question ID. Check your question set before publishing again.".into())
}

fn attachment_count(p: &mut impl Page, publication: Publication) -> Result<u64, String> {
    let Publication { course, assessment, question } = publication;
    let expected = "/course/addquestions2.php";
    if !matches_destination(&p.url(), expected, course, assessment) {
        return Err("MyOpenMath did not open the intended assessment's question list.".into());
    }
    // IMathAS addquestions2.php exposes the current assessment as itemarray. Question rows
    // hold the question-set ID at index 1. A grouped row holds its member rows at index 2.
    fn count(rows: &[Value], question: u64) -> Option<u64> {
        rows.iter().try_fold(0, |total, row| {
            if row[0] == "text" {
                return Some(total);
            }
            if let Some(children) = row[2].as_array() {
                return count(children, question).map(|n| total + n);
            }
            let _assessment_row_id = row[0].as_u64()?;
            let question_id = row[1].as_u64()?;
            let _description = row[2].as_str()?;
            let _kind = row[3].as_str()?;
            Some(total + u64::from(question_id == question))
        })
    }
    let rows = p.eval("Array.isArray(window.itemarray) ? window.itemarray : null")?;
    rows.as_array().and_then(|rows| count(rows, question))
        .ok_or_else(|| "MyOpenMath's assessment question list could not be read.".into())
}

/// Reconcile first so retrying an attachment reuses the same question-set ID.
pub fn resume_attachment(p: &mut impl Page, publication: Publication, log: &mut impl FnMut(&str)) -> Added {
    let Publication { course, assessment, question } = publication;
    let result = (|| {
        let list = format!("{MOM}/course/addquestions2.php?cid={course}&aid={assessment}");
        p.navigate(&list)?;
        match attachment_count(p, publication)? {
            1 => return Ok(()),
            0 => {}
            _ => return Err("The question appears more than once in the assessment. Check the question list.".into()),
        }
        log("Attaching the saved question to the assessment…");
        p.navigate(&format!("{MOM}/course/modquestion2.php?qsetid={question}&cid={course}&aid={assessment}&from=addq2&process=true&usedef=true"))?;
        if attachment_count(p, publication)? != 1 {
            return Err("MyOpenMath did not show exactly one copy in the assessment.".into());
        }
        Ok(())
    })();
    match result {
        Ok(()) => Added::Saved(publication),
        Err(error) => Added::SavedToSet(publication, error),
    }
}

/// Recover a save already visible in the browser without creating a second question.
pub fn attach_after_save(p: &mut impl Page, log: &mut impl FnMut(&str)) -> Result<Added, String> {
    let publication = saved_publication(p)?;
    Ok(resume_attachment(p, publication, log))
}

// ---------------------------------------------------------------------------------------------
// Creating an assessment and setting its points.
//
// WHAT THE REPO KNOWS (src/mom/learned-rules.md): an existing assessment's settings form is
// `course/addassessment2.php?id=<aid>&cid=<cid>`; its date inputs are written with the native value
// setter plus `input`/`change` events and saved with the real submit button; the save redirects to
// course.php; only a FRESH reload of the form proves what was stored; and a settings save can clear a
// field that was already right, so no save is run when nothing needs writing.
//
// VERIFIED LIVE 2026-12-04 (scratch test in a scratch class, created, re-found, deleted): the new-test form
// is `addassessment2.php?block=0&cid=<cid>&tb=b`; it has a `name` box, an `avail` radio (0 = Hide,
// 1 = Show by Dates) and a "Create Assessment" button; saving lands on the new test's question list
// (`addquestions2.php`); a fresh reload of the settings shows the name and avail=0; a second create with
// the same name finds it and writes nothing. The form has NO default-points box. On the question list
// (`addquestions2.php?aid=&cid=`) points are the `defpts` box ("Default") and one `pts-N` box per question;
// changing `defpts` alone does not save, and an empty test has no Done button.
// STILL UNVERIFIED: saving points (needs a question in the test, then `pts-N`/`defpts` and Done), and a
// same-named test inside a collapsed block (only the course page's top level is searched).
// ---------------------------------------------------------------------------------------------

/// How a create ended.
#[derive(Debug, PartialEq, Clone)]
pub enum Created {
    /// An assessment with that name already existed in the class; nothing was written.
    Existing(Assessment),
    /// A new assessment was saved and found again on a fresh course page.
    New(Assessment),
    /// Fill-only run: the new-assessment form was opened and filled, nothing was saved.
    Filled,
}

const ASSESS_FORM: &str = "/course/addassessment2.php";

/// The text of a points value as typed into MyOpenMath: at most two decimals ("2", "14.29").
/// An error for anything MyOpenMath cannot take as points per question.
pub fn points_value(points: f32) -> Result<String, String> {
    let points = f64::from(points);
    if !points.is_finite() || points <= 0.0 || points > 1000.0 {
        return Err("Points per question must be more than 0 and no more than 1000.".into());
    }
    let text = format!("{:.2}", (points * 100.0).round() / 100.0);
    Ok(text.trim_end_matches('0').trim_end_matches('.').to_owned())
}

fn same_points(a: &str, b: &str) -> bool {
    match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        (Ok(a), Ok(b)) => (a - b).abs() < 0.005,
        _ => false,
    }
}

fn same_name(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    norm(a) == norm(b)
}

fn check_assessment_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 254 {
        return Err("Give this test a name of 1 to 254 characters before creating it in MyOpenMath.".into());
    }
    Ok(name)
}

fn matches_form(raw: &str, course: u64, assessment: Option<u64>) -> bool {
    let Ok(url) = url::Url::parse(raw) else { return false };
    url.origin().ascii_serialization() == MOM && url.path() == ASSESS_FORM
        && number_param(&url, "cid") == Some(course)
        && number_param(&url, "id") == assessment
}

/// Sets the settings boxes named in the package with the native value setter (so the page's Vue
/// state sees it), and picks "hidden" when asked. Returns the ids it could not set. UNVERIFIED LIVE.
const ASSESS_FILL_JS: &str = "(q => { const missing = []; /*assess-fill*/ \
  const el = id => document.getElementById(id) || document.querySelector('[name=\"' + id + '\"]'); \
  const set = (id, v) => { const e = el(id); if (!e) { missing.push(id); return; } \
    const proto = e.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; \
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(e, v); \
    e.dispatchEvent(new Event('input', {bubbles: true})); e.dispatchEvent(new Event('change', {bubbles: true})); \
    if (e.value !== v) missing.push(id); }; \
  if (q.name !== null) set('name', q.name); \
  if (q.defpoints !== null) set('defpoints', q.defpoints); \
  if (q.hide) { const r = document.querySelector('input[name=avail][value=\"0\"]'); \
    if (!r) missing.push('avail'); else { r.click(); if (!r.checked) missing.push('avail'); } } \
  return missing; })";

/// What the settings form holds right now. UNVERIFIED LIVE.
const ASSESS_READ_JS: &str = "(() => { /*assess-read*/ \
  const v = id => (document.getElementById(id) || document.querySelector('[name=\"' + id + '\"]'))?.value ?? null; \
  const a = document.querySelector('input[name=avail]:checked'); \
  return {name: v('name'), defpoints: v('defpoints'), avail: a ? a.value : null}; })()";

/// The form's own submit button ("Save Changes" on an existing assessment; the new-assessment label is
/// UNVERIFIED LIVE, so both common labels are accepted).
const ASSESS_SUBMIT: &str = "[...document.querySelectorAll('input[type=submit], button')].find(b => \
  /^(save changes|create assessment|save)$/i.test(((b.value || b.textContent) || '').trim()) \
  && !b.disabled && b.getClientRects().length > 0)";

/// True once the browser has left the form for the course page (where MyOpenMath sends a save).
/// A new assessment's save lands on its question list (`addquestions2.php`, seen live 2026-12-04); an
/// existing assessment's settings save goes to the course page.
const LEFT_FORM: &str = "(location.pathname.endsWith('/course/course.php') || location.pathname.endsWith('/course/addquestions2.php'))";

#[derive(Debug, PartialEq)]
struct FormValues { name: String, defpoints: String, avail: Option<String> }

/// Opens the new-assessment form (`aid` None) or an existing assessment's settings form.
fn open_assess_form(p: &mut impl Page, cid: u64, aid: Option<u64>) -> Result<(), String> {
    let (url, ready) = match aid {
        None => (format!("{MOM}{ASSESS_FORM}?block=0&cid={cid}&tb=b"), "!!document.getElementById('name')"),
        Some(aid) => (format!("{MOM}{ASSESS_FORM}?id={aid}&cid={cid}"),
            "(document.getElementById('name')?.value ?? '') !== ''"),
    };
    p.navigate(&url)?;
    if !p.wait_for(ready, Duration::from_secs(20))? {
        return Err("MyOpenMath's assessment settings didn't open. Are you still signed in?".into());
    }
    if !matches_form(&p.url(), cid, aid) {
        return Err("MyOpenMath did not open the selected class's assessment settings.".into());
    }
    Ok(())
}

fn read_assess_form(p: &mut impl Page) -> Result<FormValues, String> {
    let v = p.eval(ASSESS_READ_JS)?;
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    Ok(FormValues {
        name: text("name").ok_or("MyOpenMath's settings form has no name box.")?,
        // The new-assessment form has no points box (verified live); points are set on the questions page.
        defpoints: text("defpoints").unwrap_or_default(),
        avail: text("avail"),
    })
}

/// Open a FRESH copy of an assessment's settings and read it (the only proof a save worked).
fn reload_assess_form(p: &mut impl Page, cid: u64, aid: u64) -> Result<FormValues, String> {
    open_assess_form(p, cid, Some(aid))?;
    read_assess_form(p)
}

/// What to put in the form. `None` leaves a box alone; `hide` picks the hidden radio.
struct FormJob<'a> { cid: u64, aid: Option<u64>, name: Option<&'a str>, defpoints: Option<&'a str>, hide: bool }

/// Opens the form, fills it, reads it back, and (when `save`) waits `hold` for Stop, then clicks the
/// form's submit. True when it clicked. Mirrors [`add_question_gated`]: the last safe point is just
/// before the click, a Stop seen up to the click saves nothing, and an unconfirmed click is an error.
fn fill_and_submit(
    p: &mut impl Page, job: &FormJob, save: bool, log: &mut impl FnMut(&str),
    hold: Duration, stop: &std::sync::atomic::AtomicBool,
) -> Result<bool, String> {
    open_assess_form(p, job.cid, job.aid)?;
    let package = json!({ "name": job.name, "defpoints": job.defpoints, "hide": job.hide });
    let missing = p.eval(&format!("({ASSESS_FILL_JS})(/*payload*/{package})"))?;
    if !missing.as_array().is_some_and(Vec::is_empty) {
        return Err(format!("Some boxes weren't found in MyOpenMath's assessment settings: {missing}"));
    }
    let now = read_assess_form(p)?;
    let wrong = job.name.is_some_and(|n| now.name != n)
        || job.defpoints.is_some_and(|d| !same_points(&now.defpoints, d))
        || (job.hide && now.avail.as_deref() != Some("0"));
    if wrong {
        return Err("MyOpenMath's settings form did not keep what was typed. Nothing was saved.".into());
    }
    if p.eval(&format!("/*assess-submit-find*/ !!({ASSESS_SUBMIT})"))? != Value::Bool(true) {
        return Err("Couldn't find MyOpenMath's save button for the assessment. Nothing was saved automatically.".into());
    }
    if !save {
        log("The assessment form is filled. Nothing was saved or created.");
        return Ok(false);
    }
    if held_for_stop(hold, stop, log) {
        return Err("Stopped before saving. Nothing was created or changed in MyOpenMath.".into());
    }
    log("Saving the assessment in MyOpenMath…");
    let clicked = p.click_save(&format!(
        "/*assess-submit-click*/ (() => {{ const url = new URL(location.href); \
         if (url.origin !== '{MOM}' || url.pathname !== '{ASSESS_FORM}' || url.searchParams.get('cid') !== '{cid}' \
           || (url.searchParams.get('id') ?? null) !== {id_check}) return false; \
         const b = {ASSESS_SUBMIT}; if (b) b.click(); return !!b; }})()",
        cid = job.cid,
        id_check = job.aid.map_or("null".to_owned(), |a| format!("'{a}'")),
    ), stop)?;
    match clicked {
        None => Err("Stopped before saving. Nothing was created or changed in MyOpenMath.".into()),
        Some(Value::Bool(true)) => {
            if !p.wait_for(LEFT_FORM, Duration::from_secs(30))? {
                return Err("MyOpenMath did not confirm the save. Check your course page before trying again.".into());
            }
            Ok(true)
        }
        Some(Value::Bool(false)) => Err("Save was not clicked. You can try again.".into()),
        Some(_) => Err("MyOpenMath did not confirm the Save click. Check your course page before trying again.".into()),
    }
}

/// How many questions an assessment holds now (its question list, `addquestions2.php`).
fn question_count(p: &mut impl Page, cid: u64, aid: u64) -> Result<usize, String> {
    p.navigate(&format!("{MOM}/course/addquestions2.php?cid={cid}&aid={aid}"))?;
    if !matches_destination(&p.url(), "/course/addquestions2.php", cid, aid) {
        return Err("MyOpenMath did not open the assessment's question list.".into());
    }
    let n = p.eval("/*assess-count*/ (Array.isArray(window.itemarray) \
        ? window.itemarray.filter(r => r[0] !== 'text').length : null)")?;
    n.as_u64().map(|n| n as usize).ok_or_else(|| "MyOpenMath's assessment question list could not be read.".into())
}

/// Finds the assessment named `name` in the class, or creates it (hidden from students, with
/// `points_each` as its default points per question when given). Idempotent: an assessment already
/// named so in that class is reused untouched. See [`create_assessment_gated`] for the gates.
pub fn create_assessment(
    p: &mut impl Page, cid: u64, name: &str, points_each: Option<f32>, log: &mut impl FnMut(&str),
) -> Result<Assessment, String> {
    match create_assessment_gated(p, cid, name, points_each, true, log, Duration::ZERO, &STOP_BEFORE_SAVE)? {
        Created::Existing(a) | Created::New(a) => Ok(a),
        Created::Filled => Err("The assessment was not saved.".into()),
    }
}

/// The gated create. In order: validate the name and points; check the class is one this teacher
/// teaches; look for an assessment of that name (one → reuse, several → refuse, none → create); open
/// the new-assessment form and check its address; fill name, points and "hidden"; read the form back;
/// find the submit button; (when `save`) wait `hold` for Stop and click; then prove it from a FRESH
/// course page (exactly one new assessment of that name) and a fresh settings reload (hidden, points).
/// `save` false stops after the form is filled and the button found: the zero-write live probe.
///
/// Only assessments listed on the course's top page are seen; one inside a collapsed block is not, so
/// a same-named assessment there would not be reused (UNVERIFIED LIVE).
pub fn create_assessment_gated(
    p: &mut impl Page, cid: u64, name: &str, points_each: Option<f32>, save: bool,
    log: &mut impl FnMut(&str), hold: Duration, stop: &std::sync::atomic::AtomicBool,
) -> Result<Created, String> {
    let name = check_assessment_name(name)?;
    points_each.map(points_value).transpose()?;
    log("Checking your classes in MyOpenMath…");
    if !courses(p)?.iter().any(|c| c.id == cid) {
        return Err("That class isn't one you teach in MyOpenMath. Pick a class and try again.".into());
    }
    log("Looking for an assessment with that name…");
    let before = assessments(p, cid)?;
    let same: Vec<&Assessment> = before.iter().filter(|a| same_name(&a.name, name)).collect();
    match same.as_slice() {
        [one] => {
            log("That assessment already exists in the class. Using it.");
            return Ok(Created::Existing((*one).clone()));
        }
        [] => {}
        _ => return Err(format!("More than one assessment in that class is named “{name}”. Rename or remove the extras first.")),
    }
    log("Creating the assessment…");
    // MyOpenMath's new-assessment form has no points box (verified live 2026-12-04): points are set later,
    // on the assessment's question page. The points were still checked above so a bad value fails early.
    let job = FormJob { cid, aid: None, name: Some(name), defpoints: None, hide: true };
    if !fill_and_submit(p, &job, save, log, hold, stop)? {
        return Ok(Created::Filled);
    }
    let after = assessments(p, cid)?;
    let fresh: Vec<&Assessment> = after.iter()
        .filter(|a| same_name(&a.name, name) && !before.iter().any(|b| b.id == a.id)).collect();
    let [made] = fresh.as_slice() else {
        return Err("MyOpenMath did not show exactly one new assessment with that name. Check the course page before trying again.".into());
    };
    let made = (*made).clone();
    let now = reload_assess_form(p, cid, made.id)?;
    if now.avail.as_deref() != Some("0") {
        return Err(format!("The assessment “{name}” was created but is not hidden from students. Hide it in MyOpenMath."));
    }
    log("The assessment is in MyOpenMath.");
    Ok(Created::New(made))
}

/// Makes the assessment's default points per question equal `points_each`, the value an attached
/// question takes (the attach step uses `usedef=true`). Reads first and writes nothing when it already
/// matches (a settings save can disturb a field that was fine). Refuses to change the default of an
/// assessment that already holds questions, since those would change too. True when it wrote.
pub fn ensure_default_points(
    p: &mut impl Page, cid: u64, aid: u64, points_each: f32, log: &mut impl FnMut(&str),
    hold: Duration, stop: &std::sync::atomic::AtomicBool,
) -> Result<bool, String> {
    let want = points_value(points_each)?;
    log("Checking the assessment's points…");
    open_assess_form(p, cid, Some(aid))?;
    if same_points(&read_assess_form(p)?.defpoints, &want) {
        return Ok(false);
    }
    let held = question_count(p, cid, aid)?;
    if held > 0 {
        return Err(format!(
            "That assessment already has {held} question{} at a different point value. Change its default points in MyOpenMath, or use a new assessment.",
            if held == 1 { "" } else { "s" }));
    }
    let job = FormJob { cid, aid: Some(aid), name: None, defpoints: Some(&want), hide: false };
    fill_and_submit(p, &job, true, log, hold, stop)?;
    let now = reload_assess_form(p, cid, aid)?;
    if !same_points(&now.defpoints, &want) {
        return Err(format!("MyOpenMath kept {} default points instead of {want}. Check the assessment's settings.", now.defpoints));
    }
    Ok(true)
}

/// [`add_question_gated`] that first makes the assessment's default points per question `points_each`
/// (when given and when `save`: a fill-only run writes nothing anywhere). The question is then
/// attached with those defaults. The same `hold` and `stop` guard the points write and the question.
pub fn add_question_with_points(
    p: &mut impl Page, cid: u64, aid: u64, q: &MomQuestion, points_each: Option<f32>, save: bool,
    log: &mut impl FnMut(&str), record: impl FnMut(PublishState) -> Result<(), String>,
    hold: Duration, stop: &std::sync::atomic::AtomicBool,
) -> Result<Added, String> {
    if q.name.trim().is_empty() || q.name.chars().count() > 254 {
        return Err("Give this question a description of 1 to 254 characters before opening it in MyOpenMath.".into());
    }
    if let (true, Some(points)) = (save, points_each) {
        ensure_default_points(p, cid, aid, points, log, hold, stop)?;
    }
    add_question_gated(p, cid, aid, q, save, log, record, hold, stop)
}

/// The saved MyOpenMath sign-in, if any: (username, password) from the OS keychain.
pub fn saved_login() -> Option<(String, String)> {
    let user = keyring::Entry::new(KEYRING_SERVICE, "username").ok()?.get_password().ok()?;
    let pass = keyring::Entry::new(KEYRING_SERVICE, "password").ok()?.get_password().ok()?;
    Some((user, pass))
}

/// Saves (Some) or forgets (None) the MyOpenMath sign-in in the OS keychain.
pub fn store_login(login: Option<(&str, &str)>) -> Result<(), String> {
    let entry = |k: &str| keyring::Entry::new(KEYRING_SERVICE, k).map_err(|e| format!("The keychain isn't available: {e}"));
    match login {
        Some((user, pass)) => {
            entry("username")?.set_password(user).map_err(|e| format!("Could not save to the keychain: {e}"))?;
            entry("password")?.set_password(pass).map_err(|e| format!("Could not save to the keychain: {e}"))
        }
        None => {
            for k in ["username", "password"] {
                match entry(k)?.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => {}
                    Err(e) => return Err(format!("Could not remove it from the keychain: {e}")),
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records navigations and answers scripts from a list of (substring of the script, answer).
    struct Fake { visited: Vec<String>, answers: Vec<(&'static str, Value)>, scripts: Vec<String>, at: String, lists: std::collections::VecDeque<Value>, wrong_landing: bool }
    impl Page for Fake {
        fn navigate(&mut self, url: &str) -> Result<(), String> { self.visited.push(url.into());
            self.at = if url.contains("usedef=true") {
                let aid = if self.wrong_landing { 3 } else { 2 };
                format!("{MOM}/course/addquestions2.php?cid=1&aid={aid}")
            } else { url.into() };
            Ok(()) }
        fn eval(&mut self, js: &str) -> Result<Value, String> {
            self.scripts.push(js.into());
            if js.contains("itemarray") { return Ok(self.lists.pop_front().unwrap_or(Value::Null)); }
            Ok(self.answers.iter().find(|(k, _)| js.contains(k)).map(|(_, v)| v.clone()).unwrap_or(Value::Null))
        }
        fn wait_for(&mut self, cond: &str, _: Duration) -> Result<bool, String> {
            // Saving lands on "Question Added to QuestionSet"; the "using Defaults" link then goes
            // to the assessment's list.
            if cond.contains("usedef") { self.at = format!("{MOM}/course/moddataset.php?process=true&id=9&frompot=1"); }
            else if cond.contains("addquestions") && self.at.contains("modquestion2") { self.at = format!("{MOM}/course/addquestions2.php?cid=1&aid=2"); }
            Ok(true)
        }
        fn url(&mut self) -> String { self.at.clone() }
    }
    fn fake(answers: Vec<(&'static str, Value)>) -> Fake { Fake { visited: vec![], answers, scripts: vec![], at: String::new(), lists: Default::default(), wrong_landing: false } }

    fn q() -> MomQuestion {
        MomQuestion { name: "Add one".into(), qtype: "number".into(), control: "$a = rand(1,9)\n$answer = $a+1".into(),
            qtext: "What is `$a+1`? $answerbox".into(), answer_code: "$solutionguide = 'add one'".into(), ..Default::default() }
    }

    const PUBLICATION: Publication = Publication { course: 1, assessment: 2, question: 9 };

    #[test]
    fn preview_disables_editor_submissions_without_saving() {
        let mut page = fake(vec![("missing", json!([])), ("event.preventDefault()", json!(true))]);
        let result = preview_question(&mut page, 1, 2, &q(), &mut |_| {}).unwrap();
        assert!(matches!(result, Added::Filled));
        assert_eq!(page.visited.len(), 1);
        assert!(page.scripts.iter().any(|script| script.contains("element.disabled = true")));
        assert!(!page.scripts.iter().any(|script| script.contains("b.click()")));
    }

    fn saved_link() -> String {
        format!("{MOM}/course/modquestion2.php?qsetid=9&cid=1&aid=2&from=addq2&process=true&usedef=true")
    }

    #[test]
    fn publishing_checks_the_exact_assessment_and_records_before_attachment() {
        let mut p = fake(vec![("missing", json!([])), ("=== 'Save'", json!(true)), ("a ? a.href", json!(saved_link()))]);
        p.lists.extend([json!([]), json!([[1, 0, [[25, 9, "Add one", "number"]], 1]])]);
        let mut journal = Vec::new();
        let r = add_question_recorded(&mut p, 1, 2, &q(), true, &mut |_| {}, |publication| {
            journal.push(publication);
            Ok(())
        });
        assert_eq!(r, Ok(Added::Saved(PUBLICATION)));
        assert_eq!(journal, vec![PublishState::AwaitingConfirmation, PublishState::SavedToSet(PUBLICATION)]);
        assert_eq!(p.visited.last(), Some(&saved_link()));
        assert!(p.scripts.iter().any(|s| s.contains("window.itemarray")));
    }

    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    fn ready_to_save() -> Fake {
        let mut p = fake(vec![("missing", json!([])), ("=== 'Save'", json!(true)), ("a ? a.href", json!(saved_link()))]);
        p.lists.extend([json!([]), json!([[1, 0, [[25, 9, "Add one", "number"]], 1]])]);
        p
    }

    fn clicked_save(p: &Fake) -> bool { p.scripts.iter().any(|s| s.contains("b.click()")) }

    #[test]
    fn the_hold_waits_before_save_and_counts_down_where_the_teacher_can_see_it() {
        let (stop, mut p, mut lines) = (AtomicBool::new(false), ready_to_save(), Vec::<String>::new());
        let began = std::time::Instant::now();
        let r = add_question_gated(&mut p, 1, 2, &q(), true, &mut |l| lines.push(l.into()), |_| Ok(()),
            Duration::from_millis(1200), &stop);
        assert_eq!(r, Ok(Added::Saved(PUBLICATION)));
        assert!(began.elapsed() >= Duration::from_millis(1200), "Save came before the hold ended");
        assert!(clicked_save(&p));
        let counts: Vec<&String> = lines.iter().filter(|l| is_save_hold(l)).collect();
        assert_eq!(counts.len(), 2, "one line per second left: {lines:?}");
        assert!(counts[0].contains("2…") && counts[1].contains("1…"));
        assert!(counts.iter().all(|l| l.contains("Stop adding")));
        // The countdown comes first and "Saving…" only once the hold is over.
        let saving = lines.iter().position(|l| l.starts_with("Saving")).unwrap();
        assert!(lines.iter().position(|l| is_save_hold(l)).unwrap() < saving);
        assert!(lines[saving..].iter().all(|l| !is_save_hold(l)));
    }

    #[test]
    fn stop_pressed_during_the_hold_saves_nothing() {
        let (stop, mut p, mut journal) = (AtomicBool::new(false), ready_to_save(), Vec::new());
        let began = std::time::Instant::now();
        let r = std::thread::scope(|s| {
            s.spawn(|| { std::thread::sleep(Duration::from_millis(300)); stop.store(true, SeqCst); });
            add_question_gated(&mut p, 1, 2, &q(), true, &mut |_| {}, |state| { journal.push(state); Ok(()) },
                Duration::from_secs(10), &stop)
        });
        assert_eq!(r, Err("Stopped before saving. Nothing was added to MyOpenMath.".into()));
        assert!(began.elapsed() < Duration::from_secs(5), "Stop did not end the hold");
        assert!(!clicked_save(&p), "Save was clicked after Stop");
        assert!(journal.is_empty(), "nothing is recorded as sent: {journal:?}");
        assert_eq!(p.visited.len(), 1, "no attachment page was opened");
        assert!(!stop.load(SeqCst), "the press is used up, so the next add is not stopped");
    }

    #[test]
    fn stop_pressed_before_the_hold_begins_still_lands() {
        let (stop, mut p) = (AtomicBool::new(true), ready_to_save());
        let r = add_question_gated(&mut p, 1, 2, &q(), true, &mut |_| {}, |_| Ok(()), SAVE_HOLD, &stop);
        assert!(r.unwrap_err().starts_with("Stopped before saving"));
        assert!(!clicked_save(&p));
    }

    #[test]
    fn a_stop_after_the_receipt_is_written_still_prevents_save() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut page = ready_to_save();
        let stop = AtomicBool::new(false);
        let mut states = Vec::new();
        let result = add_question_gated(&mut page, 7, 11, &q(), true, &mut |_| {}, |state| {
            if state == PublishState::AwaitingConfirmation {
                stop.store(true, Ordering::Release);
            }
            states.push(state);
            Ok(())
        }, Duration::ZERO, &stop);

        assert!(result.unwrap_err().starts_with("Stopped before saving"));
        assert!(!clicked_save(&page));
        assert_eq!(states, vec![PublishState::AwaitingConfirmation, PublishState::ReadyToSave]);
    }

    #[test]
    fn without_a_press_the_hold_ends_and_publishes_with_the_finish_unchanged() {
        let (stop, mut p, mut journal) = (AtomicBool::new(false), ready_to_save(), Vec::new());
        let r = add_question_gated(&mut p, 1, 2, &q(), true, &mut |_| {}, |state| { journal.push(state); Ok(()) },
            Duration::from_millis(150), &stop);
        assert_eq!(r, Ok(Added::Saved(PUBLICATION)));
        assert_eq!(journal, vec![PublishState::AwaitingConfirmation, PublishState::SavedToSet(PUBLICATION)]);
        assert_eq!(p.visited.last(), Some(&saved_link()));
    }

    #[test]
    fn the_hold_is_long_enough_to_press_stop_but_not_a_stall() {
        assert!(SAVE_HOLD >= Duration::from_millis(2000) && SAVE_HOLD <= Duration::from_secs(4));
        let mut lines = Vec::<String>::new();
        assert!(!held_for_stop(Duration::ZERO, &AtomicBool::new(false), &mut |l| lines.push(l.into())));
        assert!(lines.is_empty(), "a zero hold says nothing");
    }

    #[test]
    fn preview_ends_after_filling_even_when_the_page_could_offer_an_attachment() {
        let mut p = fake(vec![("missing", json!([])), ("a ? a.href", json!(saved_link()))]);
        assert_eq!(add_question(&mut p, 1, 2, &q(), false, &mut |_| {}), Ok(Added::Filled));
        assert!(!p.scripts.iter().any(|s| s.contains("=== 'Save'")));
        assert_eq!(p.visited.len(), 1);
    }

    #[test]
    fn confirmed_no_click_allows_retry_but_an_uncertain_click_does_not() {
        for (reply, can_retry) in [(json!(false), true), (Value::Null, false)] {
            let mut p = fake(vec![("missing", json!([])), ("return !!b", reply), ("=== 'Save'", json!(true))]);
            let mut journal = Vec::new();
            assert!(add_question_recorded(&mut p, 1, 2, &q(), true, &mut |_| {}, |state| {
                journal.push(state);
                Ok(())
            }).is_err());
            assert_eq!(journal.first(), Some(&PublishState::AwaitingConfirmation));
            assert_eq!(journal.last() == Some(&PublishState::ReadyToSave), can_retry);
        }
    }

    #[test]
    fn missing_or_wrong_destination_after_attachment_is_unconfirmed() {
        for wrong_landing in [false, true] {
            let mut p = fake(vec![]);
            p.lists.extend([json!([]), json!([[26, 90, "Different question", "number"]])]);
            p.wrong_landing = wrong_landing;
            assert!(matches!(resume_attachment(&mut p, PUBLICATION, &mut |_| {}), Added::SavedToSet(PUBLICATION, _)));
        }
    }

    #[test]
    fn retry_does_not_attach_a_question_already_present_or_duplicated() {
        for (count, expected) in [(1, true), (2, false)] {
            let mut p = fake(vec![]);
            p.lists.push_back(json!(vec![json!([25, 9, "Add one", "number"]); count]));
            assert_eq!(matches!(resume_attachment(&mut p, PUBLICATION, &mut |_| {}), Added::Saved(PUBLICATION)), expected);
            assert_eq!(p.visited.len(), 1);
        }
    }

    #[test]
    fn different_save_destination_does_not_attach() {
        let link = saved_link().replace("&aid=2", "&aid=3");
        let mut p = fake(vec![("missing", json!([])), ("=== 'Save'", json!(true)), ("a ? a.href", json!(link))]);
        assert!(add_question(&mut p, 1, 2, &q(), true, &mut |_| {}).unwrap_err().contains("different destination"));
        assert_eq!(p.visited.len(), 1);
    }

    #[test]
    fn a_missing_box_is_reported() {
        let mut p = fake(vec![("missing", json!(["solution"]))]);
        let e = add_question(&mut p, 1, 2, &q(), true, &mut |_| {}).unwrap_err();
        assert!(e.contains("solution"));
    }

    #[test]
    fn lists_parse() {
        let mut p = fake(vec![("transfercourse", json!([{"id": 334437, "name": "Global Question Class"}]))]);
        assert_eq!(courses(&mut p).unwrap(), vec![Course { id: 334437, name: "Global Question Class".into() }]);
        let mut p = fake(vec![("assess2/?cid=", json!([{"id": 24473576, "name": "D.A.D test"}]))]);
        assert_eq!(assessments(&mut p, 334437).unwrap()[0].name, "D.A.D test");
        assert!(p.visited[0].ends_with("cid=334437"));
    }

    #[test]
    fn the_password_goes_in_as_a_json_string() {
        let mut p = fake(vec![("input[type=password]", json!(true)), ("logout", json!(true))]);
        assert!(sign_in_with(&mut p, "t\"eacher", "p'a\"ss").unwrap());
        let s = p.scripts.iter().find(|s| s.contains("input[type=password]")).unwrap();
        assert!(s.contains(r#""t\"eacher""#) && s.contains(r#""p'a\"ss""#));
    }

    // ---- creating an assessment and setting points -------------------------------------------

    /// A MyOpenMath that remembers things: the teacher's classes, each class's assessments with the
    /// settings the form shows, the form currently open (name, default points, shown/hidden), and
    /// which question lists hold questions. It only changes anything when the click script runs,
    /// the way the real site only changes when the form is submitted. Question-editor pages are
    /// handed to the older [`Fake`], so a points-then-question run goes through both.
    #[derive(Default)]
    struct Mom {
        classes: Vec<(u64, String)>,
        rows: std::collections::BTreeMap<u64, Vec<Row>>,
        held: std::collections::BTreeMap<u64, usize>,
        next_id: u64,
        at: String,
        order: Vec<String>,
        form: Option<Form>,
        saved: bool,
        clicks: usize,
        refuse_form: bool,
        drop_save: bool,
        keep_shown: bool,
        no_submit: bool,
        lacks: Vec<&'static str>,
        inner: Option<Fake>,
        in_inner: bool,
    }
    #[derive(Clone)]
    struct Row { id: u64, name: String, defpoints: String, avail: String }
    struct Form { cid: u64, edit: Option<u64>, name: String, defpoints: String, avail: String }

    impl Mom {
        fn new() -> Self { Mom { classes: vec![(1, "Stats".into())], next_id: 100, ..Default::default() } }
        fn with_assessment(mut self, cid: u64, id: u64, name: &str, defpoints: &str) -> Self {
            self.rows.entry(cid).or_default().push(Row { id, name: name.into(), defpoints: defpoints.into(), avail: "1".into() });
            self
        }
        fn list(&self, cid: u64) -> Vec<&Row> { self.rows.get(&cid).map(|r| r.iter().collect()).unwrap_or_default() }
        fn opened_settings(&self) -> bool { self.order.iter().any(|u| u.contains("addassessment2.php")) }
    }

    fn query(url: &str, key: &str) -> Option<u64> {
        url::Url::parse(url).ok()?.query_pairs().find(|(k, _)| k == key)?.1.parse().ok()
    }

    impl Page for Mom {
        fn navigate(&mut self, url: &str) -> Result<(), String> {
            self.order.push(url.into());
            self.in_inner = ["moddataset", "addquestions2", "modquestion2"].iter().any(|k| url.contains(k));
            if self.in_inner { return self.inner.as_mut().expect("question pages need the inner fake").navigate(url); }
            self.at = url.into();
            self.form = None;
            if url.contains("addassessment2.php") {
                let cid = query(url, "cid").unwrap_or(0);
                if !self.classes.iter().any(|c| c.0 == cid) { self.at = format!("{MOM}/index.php"); return Ok(()); }
                let edit = query(url, "id");
                self.form = match edit {
                    None => Some(Form { cid, edit, name: String::new(), defpoints: "10".into(), avail: "1".into() }),
                    Some(id) => self.list(cid).into_iter().find(|r| r.id == id)
                        .map(|r| Form { cid, edit, name: r.name.clone(), defpoints: r.defpoints.clone(), avail: r.avail.clone() }),
                };
            }
            Ok(())
        }
        fn eval(&mut self, js: &str) -> Result<Value, String> {
            if js.contains("/*assess-fill*/") {
                let payload: Value = serde_json::from_str(js.split_once("/*payload*/").unwrap().1.trim_end().trim_end_matches(')')).unwrap();
                let (lacks, form) = (self.lacks.clone(), self.form.as_mut().expect("fill needs an open form"));
                let mut missing = vec![];
                if let Some(n) = payload["name"].as_str() { if lacks.contains(&"name") { missing.push("name") } else { form.name = n.into() } }
                if let Some(d) = payload["defpoints"].as_str() { if lacks.contains(&"defpoints") { missing.push("defpoints") } else { form.defpoints = d.into() } }
                if payload["hide"] == json!(true) { if lacks.contains(&"avail") { missing.push("avail") } else if !self.keep_shown { form.avail = "0".into() } }
                return Ok(json!(missing));
            }
            if js.contains("/*assess-read*/") {
                let f = self.form.as_ref().expect("read needs an open form");
                return Ok(json!({"name": f.name, "defpoints": f.defpoints, "avail": f.avail}));
            }
            if js.contains("/*assess-submit-find*/") { return Ok(json!(self.form.is_some() && !self.no_submit)); }
            if js.contains("/*assess-submit-click*/") {
                // The script only clicks when it is still on this class's form; mirror that check.
                let f = self.form.as_ref().expect("click needs an open form");
                assert!(js.contains(&format!("get('cid') !== '{}'", f.cid)), "the click must re-check the class");
                assert!(js.contains(&format!("!== {}", f.edit.map_or("null".to_owned(), |a| format!("'{a}'")))), "the click must re-check the assessment id");
                self.clicks += 1;
                let (cid, edit, name, defpoints, avail) = (f.cid, f.edit, f.name.clone(), f.defpoints.clone(), f.avail.clone());
                if !self.drop_save {
                    let rows = self.rows.entry(cid).or_default();
                    match edit {
                        Some(id) => if let Some(r) = rows.iter_mut().find(|r| r.id == id) { r.defpoints = defpoints; r.name = name; r.avail = avail; },
                        None => { rows.push(Row { id: self.next_id, name, defpoints, avail }); self.next_id += 1; }
                    }
                }
                self.saved = true;
                self.at = format!("{MOM}/course/course.php?folder=0&cid={cid}");
                self.form = None;
                return Ok(json!(true));
            }
            if js.contains("/*assess-count*/") {
                let aid = query(&self.inner.as_ref().unwrap().at, "aid").unwrap();
                return Ok(json!(self.held.get(&aid).copied().unwrap_or(0)));
            }
            if self.in_inner { return self.inner.as_mut().unwrap().eval(js); }
            if js.contains("transfercourse") {
                return Ok(json!(self.classes.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>()));
            }
            if js.contains("assess2/?cid=") {
                let cid = query(&self.at, "cid").unwrap_or(0);
                return Ok(json!(self.list(cid).iter().map(|r| json!({"id": r.id, "name": r.name})).collect::<Vec<_>>()));
            }
            Ok(Value::Null)
        }
        fn wait_for(&mut self, cond: &str, limit: Duration) -> Result<bool, String> {
            if cond.contains("getElementById('name')") { return Ok(self.form.is_some() && !self.refuse_form); }
            if cond == LEFT_FORM { return Ok(self.saved); }
            if self.in_inner { return self.inner.as_mut().unwrap().wait_for(cond, limit); }
            Ok(true)
        }
        fn url(&mut self) -> String { if self.in_inner { self.inner.as_mut().unwrap().url() } else { self.at.clone() } }
    }

    fn log_nothing() -> impl FnMut(&str) { |_: &str| {} }
    fn no_stop() -> AtomicBool { AtomicBool::new(false) }

    #[test]
    fn creating_makes_one_hidden_assessment_with_the_points() {
        let mut mom = Mom::new().with_assessment(1, 5, "Chapter 4 Group Test", "10");
        let made = create_assessment(&mut mom, 1, "  Chapter 5 Group Test ", Some(2.0), &mut log_nothing()).unwrap();
        assert_eq!(made, Assessment { id: 100, name: "Chapter 5 Group Test".into() });
        assert_eq!(mom.list(1).len(), 2, "exactly one was added");
        let row = mom.list(1).into_iter().find(|r| r.id == 100).unwrap().clone();
        // The real new-test form has no points box, so creating leaves points alone (set on the questions page).
        assert_eq!(row.avail.as_str(), "0", "hidden from students");
        assert_eq!(mom.clicks, 1);
        assert!(mom.order.iter().any(|u| u.ends_with("addassessment2.php?block=0&cid=1&tb=b")), "{:?}", mom.order);
        assert!(mom.order.last().unwrap().contains("addassessment2.php?id=100&cid=1"), "ends on a fresh reload");
    }

    #[test]
    fn an_assessment_that_already_has_the_name_is_reused_not_duplicated() {
        for typed in ["Chapter 5 Group Test", "  chapter 5   GROUP test "] {
            let mut mom = Mom::new().with_assessment(1, 7, "Chapter 5 Group Test", "10");
            let got = create_assessment(&mut mom, 1, typed, Some(3.0), &mut log_nothing()).unwrap();
            assert_eq!(got.id, 7);
            assert_eq!(mom.list(1).len(), 1);
            assert!(!mom.opened_settings(), "reuse opens no settings form");
            assert_eq!(mom.clicks, 0);
            assert_eq!(mom.list(1)[0].defpoints, "10", "reuse leaves the assessment untouched");
        }
        // The same name in ANOTHER class is not a match.
        let mut mom = Mom::new().with_assessment(2, 7, "Chapter 5 Group Test", "10");
        mom.classes.push((2, "Algebra".into()));
        assert_eq!(create_assessment(&mut mom, 1, "Chapter 5 Group Test", None, &mut log_nothing()).unwrap().id, 100);
    }

    #[test]
    fn two_assessments_with_the_name_are_refused_not_guessed() {
        let mut mom = Mom::new().with_assessment(1, 7, "Quiz", "10").with_assessment(1, 8, "quiz", "10");
        let e = create_assessment(&mut mom, 1, "Quiz", None, &mut log_nothing()).unwrap_err();
        assert!(e.contains("More than one"), "{e}");
        assert_eq!((mom.clicks, mom.list(1).len()), (0, 2));
    }

    #[test]
    fn fill_only_opens_and_checks_the_form_but_writes_nothing() {
        let mut mom = Mom::new();
        let r = create_assessment_gated(&mut mom, 1, "Quiz", Some(2.5), false, &mut log_nothing(), Duration::ZERO, &no_stop());
        assert_eq!(r, Ok(Created::Filled));
        assert_eq!((mom.clicks, mom.list(1).len()), (0, 0));
        assert!(mom.opened_settings());
    }

    #[test]
    fn stop_before_save_creates_nothing_and_is_used_up() {
        for stop_first in [true, false] {
            let mut mom = Mom::new();
            let stop = AtomicBool::new(stop_first);
            let r = std::thread::scope(|s| {
                if !stop_first { s.spawn(|| { std::thread::sleep(Duration::from_millis(200)); stop.store(true, SeqCst); }); }
                create_assessment_gated(&mut mom, 1, "Quiz", None, true, &mut log_nothing(), Duration::from_secs(10), &stop)
            });
            assert!(r.unwrap_err().starts_with("Stopped before saving"));
            assert_eq!((mom.clicks, mom.list(1).len()), (0, 0));
            assert!(!stop.load(SeqCst), "the press is consumed");
        }
    }

    #[test]
    fn the_hold_counts_down_before_a_create_is_clicked() {
        let mut mom = Mom::new();
        let (stop, mut lines) = (no_stop(), Vec::<String>::new());
        create_assessment_gated(&mut mom, 1, "Quiz", None, true, &mut |l| lines.push(l.into()), Duration::from_millis(1100), &stop).unwrap();
        assert!(lines.iter().any(|l| is_save_hold(l)), "{lines:?}");
        assert_eq!(mom.clicks, 1);
    }

    #[test]
    fn create_refuses_what_it_cannot_do_and_writes_nothing() {
        let attempt = |mom: &mut Mom, cid: u64, name: &str, pts: Option<f32>| create_assessment(mom, cid, name, pts, &mut log_nothing());
        let mut m = Mom::new();
        assert!(attempt(&mut m, 9, "Quiz", None).unwrap_err().contains("isn't one you teach"), "class missing");
        assert!(attempt(&mut m, 1, "   ", None).unwrap_err().contains("1 to 254"), "name empty");
        assert!(attempt(&mut m, 1, &"x".repeat(255), None).unwrap_err().contains("1 to 254"), "name too long");
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY, 5000.0] {
            assert!(attempt(&mut m, 1, "Quiz", Some(bad)).unwrap_err().contains("Points per question"), "{bad}");
        }
        assert!(m.order.is_empty() || !m.opened_settings(), "nothing was opened for a refused request");
        assert_eq!(m.clicks, 0);

        let mut m = Mom::new(); m.refuse_form = true;
        assert!(attempt(&mut m, 1, "Quiz", None).unwrap_err().contains("didn't open"), "page refuses the form");

        let mut m = Mom::new(); m.lacks = vec!["name"];
        assert!(attempt(&mut m, 1, "Quiz", Some(2.0)).unwrap_err().contains("name"), "a box is missing");
        assert_eq!(m.clicks, 0);

        let mut m = Mom::new(); m.no_submit = true;
        assert!(attempt(&mut m, 1, "Quiz", None).unwrap_err().contains("save button"));
        assert_eq!(m.clicks, 0);

        let mut m = Mom::new(); m.drop_save = true;
        assert!(attempt(&mut m, 1, "Quiz", None).unwrap_err().contains("exactly one new assessment"), "click that stored nothing");
        assert_eq!(m.list(1).len(), 0);

        let mut m = Mom::new(); m.keep_shown = true;
        let e = attempt(&mut m, 1, "Quiz", None).unwrap_err();
        assert!(e.contains("did not keep what was typed"), "{e}");
        assert_eq!(m.clicks, 0, "a form that did not take the hidden choice is never saved");
    }

    #[test]
    fn a_page_that_ignores_the_form_after_the_click_is_caught_on_the_fresh_reload() {
        // The form took everything, but the saved assessment came back shown: fail closed.
        struct ShowsAfterSave(Mom);
        impl Page for ShowsAfterSave {
            fn navigate(&mut self, u: &str) -> Result<(), String> { self.0.navigate(u) }
            fn eval(&mut self, js: &str) -> Result<Value, String> {
                let v = self.0.eval(js)?;
                if js.contains("/*assess-submit-click*/") { for r in self.0.rows.values_mut().flatten() { r.avail = "1".into(); } }
                Ok(v)
            }
            fn wait_for(&mut self, c: &str, l: Duration) -> Result<bool, String> { self.0.wait_for(c, l) }
            fn url(&mut self) -> String { self.0.url() }
        }
        let mut shows = ShowsAfterSave(Mom::new());
        let e = create_assessment(&mut shows, 1, "Quiz", None, &mut log_nothing()).unwrap_err();
        assert!(e.contains("not hidden from students"), "{e}");
    }

    #[test]
    fn default_points_are_read_first_and_only_written_when_they_differ() {
        let two = |m: &mut Mom| ensure_default_points(m, 1, 2, 2.0, &mut log_nothing(), Duration::ZERO, &no_stop());
        // Already right (even typed "2.00"): no write at all.
        let mut m = Mom::new().with_assessment(1, 2, "T", "2.00");
        assert_eq!(two(&mut m), Ok(false));
        assert_eq!(m.clicks, 0);
        // Empty assessment with another default: written, and proven from a fresh reload.
        let mut m = Mom::new().with_assessment(1, 2, "T", "10");
        m.inner = Some(ready_to_save());
        assert_eq!(two(&mut m), Ok(true));
        assert_eq!((m.clicks, m.list(1)[0].defpoints.as_str()), (1, "2"));
        assert_eq!(m.list(1)[0].avail, "1", "points are written without touching visibility");
        // A page that lets the value revert is an error.
        let mut m = Mom::new().with_assessment(1, 2, "T", "10");
        m.inner = Some(ready_to_save());
        m.drop_save = true;
        assert!(two(&mut m).unwrap_err().contains("kept 10 default points"));
    }

    #[test]
    fn default_points_of_an_assessment_with_questions_are_never_changed() {
        let mut m = Mom::new().with_assessment(1, 2, "T", "10");
        m.inner = Some(ready_to_save());
        m.held.insert(2, 3);
        let e = ensure_default_points(&mut m, 1, 2, 2.0, &mut log_nothing(), Duration::ZERO, &no_stop()).unwrap_err();
        assert!(e.contains("already has 3 questions"), "{e}");
        assert_eq!((m.clicks, m.list(1)[0].defpoints.as_str()), (0, "10"));
    }

    #[test]
    fn fractional_points_are_rounded_to_two_places() {
        assert_eq!(points_value(100.0 / 7.0), Ok("14.29".into()));
        assert_eq!(points_value(2.0), Ok("2".into()));
        assert_eq!(points_value(2.5), Ok("2.5".into()));
        let mut m = Mom::new();
        create_assessment(&mut m, 1, "Quiz", Some(100.0 / 7.0), &mut log_nothing()).unwrap();
        assert_eq!(m.list(1).len(), 1);
    }

    fn mom_with_editor() -> Mom {
        let mut m = Mom::new().with_assessment(1, 2, "Chapter 5 Group Test", "10");
        m.inner = Some(ready_to_save());
        m
    }

    #[test]
    fn a_question_added_with_points_sets_the_points_first_then_saves_the_question() {
        let (stop, mut m) = (no_stop(), mom_with_editor());
        let mut journal = Vec::new();
        let r = add_question_with_points(&mut m, 1, 2, &q(), Some(2.0), true, &mut log_nothing(),
            |s| { journal.push(s); Ok(()) }, Duration::ZERO, &stop);
        assert_eq!(r, Ok(Added::Saved(PUBLICATION)));
        assert_eq!(m.list(1)[0].defpoints, "2");
        assert_eq!(journal, vec![PublishState::AwaitingConfirmation, PublishState::SavedToSet(PUBLICATION)]);
        let at = |needle: &str| m.order.iter().position(|u| u.contains(needle)).unwrap();
        assert!(at("addassessment2.php?id=2") < at("moddataset.php"), "points before the question editor: {:?}", m.order);
        assert!(m.inner.as_ref().unwrap().scripts.iter().any(|s| s.contains("b.click()")));
    }

    #[test]
    fn without_points_or_without_save_no_points_form_is_opened() {
        let stop = no_stop();
        let mut m = mom_with_editor();
        add_question_with_points(&mut m, 1, 2, &q(), None, true, &mut log_nothing(), |_| Ok(()), Duration::ZERO, &stop).unwrap();
        assert!(!m.opened_settings(), "no points asked for, none written");
        let mut m = mom_with_editor();
        let r = add_question_with_points(&mut m, 1, 2, &q(), Some(2.0), false, &mut log_nothing(), |_| Ok(()), Duration::ZERO, &stop);
        assert_eq!(r, Ok(Added::Filled));
        assert!(!m.opened_settings() && m.clicks == 0, "a fill-only run writes nothing, points included");
    }

    #[test]
    fn stop_during_the_points_step_leaves_the_assessment_and_the_question_alone() {
        let stop = AtomicBool::new(true);
        let mut m = mom_with_editor();
        let r = add_question_with_points(&mut m, 1, 2, &q(), Some(2.0), true, &mut log_nothing(), |_| panic!("nothing is recorded"), SAVE_HOLD, &stop);
        assert!(r.unwrap_err().starts_with("Stopped before saving"));
        assert_eq!((m.clicks, m.list(1)[0].defpoints.as_str()), (0, "10"));
        assert!(!m.order.iter().any(|u| u.contains("moddataset")), "the question editor was never opened");
    }

    #[test]
    fn a_bad_question_name_is_refused_before_any_points_are_written() {
        let mut bad = q(); bad.name = "  ".into();
        let mut m = mom_with_editor();
        let r = add_question_with_points(&mut m, 1, 2, &bad, Some(2.0), true, &mut log_nothing(), |_| Ok(()), Duration::ZERO, &no_stop());
        assert!(r.unwrap_err().contains("description"));
        assert!(m.order.is_empty());
    }
}
