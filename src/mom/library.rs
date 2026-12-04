//! The question library: every question in the S.T.E.V.E. bank and in My Questions, with what a teacher
//! filters by (book, topic, type, level, where it is used, status). Reads files; no UI.
//!
//! The picker that reuses a question in a worksheet is this list with its reuse rule on top
//! (`ebook::proposal_bank`), so the two never disagree about which book a question is in.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

use super::ebook::{auto_graded_kind, bank_label, read_indexed_source, read_question_index, valid_reuse_question};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Its self-test passed.
    Ready,
    /// In the bank but never checked; it is checked when it is drafted.
    NeedsCheck,
    /// Its self-test failed.
    Broken,
    /// An essay or file answer: the teacher marks it.
    NotAutoGraded,
    /// In MyOpenMath and in an assignment, but its code has not been copied here.
    InMyOpenMath,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Ready => "Ready",
            Status::NeedsCheck => "Needs check",
            Status::Broken => "Broken",
            Status::NotAutoGraded => "Not auto-graded",
            Status::InMyOpenMath => "In MyOpenMath only",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub title: String,
    /// The section it was filed under in an assignment ("7.1 Sets"); empty when it was in none.
    pub section: String,
    pub source: String,
    /// The question's file in the bank, relative to the bank folder; None for My Questions.
    pub path: Option<PathBuf>,
    pub books: Vec<String>,
    pub topic: String,
    pub kind: String,
    pub status: Status,
    /// Student levels of the books and tracks it is used in ("College", "High school").
    pub levels: Vec<String>,
    /// How it is used: "Homework", "Practice", "Group", "Individual", "Lab".
    pub used_in: Vec<String>,
    /// The chapters whose assignments hold it, named by the assignment ("Integrated Math 1, chapter 5").
    pub chapters: Vec<String>,
    /// The lessons whose assignments hold it ("5.1 Working with Multi-Variable Equations").
    pub lessons: Vec<String>,
    /// How many assignments hold it.
    pub assignments: usize,
    pub mine: bool,
    /// Can stand in for a question in a worksheet (the picker's rule).
    pub reusable: bool,
    /// Names this question and its code, for the kept self-test results.
    pub key: String,
    /// What the teacher's labels are kept under: it stays the same when the question is edited
    /// (`mine:<saved id>`, `bank:<file in the bank>`, `qid:<MyOpenMath id>`). See `labels`.
    pub id: String,
    /// Why its self-test failed (the first problem), when it did.
    pub problem: Option<String>,
    /// Its status comes from a self-test run in D.A.D, not from the bank's index.
    pub checked_here: bool,
    /// MyOpenMath's id and the course to open it from, for a question that came from an assignment.
    pub qid: Option<String>,
    pub cid: Option<String>,
    /// A thing to know before using it ("its picture is not copied").
    pub warning: Option<String>,
    haystack: String,
}

impl Entry {
    fn new(title: String, section: String, source: String, path: Option<PathBuf>, topic: String, kind: String, status: Status, usage: Usage, mine: bool, reusable: bool) -> Entry {
        let books: Vec<String> = usage.books.into_iter().collect();
        let haystack = [title.as_str(), section.as_str(), topic.as_str(), kind.as_str()]
            .into_iter().chain(books.iter().map(String::as_str)).collect::<Vec<_>>().join(" ").to_lowercase();
        Entry {
            title, section, source, path, books, topic, kind, status,
            levels: usage.levels.into_iter().collect(),
            used_in: usage.kinds.into_iter().collect(),
            chapters: usage.chapters.into_iter().collect(),
            lessons: usage.lessons.into_iter().collect(),
            assignments: usage.assignments.len(), mine, reusable, haystack,
            key: String::new(), id: String::new(), problem: None, checked_here: false, qid: None, cid: None, warning: None,
        }
    }
}

/// The result of running a question's self-test in D.A.D.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Check {
    pub pass: bool,
    /// The first thing the self-test found wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Self-test results by [`check_key`].
pub type Checks = HashMap<String, Check>;

const CHECKS: &str = "mom/library-checks.json";

pub fn load_checks() -> Checks { crate::store::load_json(CHECKS).unwrap_or_default() }

pub fn save_checks(checks: &Checks) -> Result<(), String> { crate::store::save_json(CHECKS, checks) }

/// What a result is kept under: the question's place and a fingerprint of its code, so a question
/// that was edited is checked again.
pub fn check_key(place: &str, source: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in source.bytes() { hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3); }
    format!("{place}#{hash:016x}")
}

fn first_problem(result: &super::engine::SelftestResponse) -> Option<String> {
    result.fatal.clone().or_else(|| result.runs.iter().find(|run| !run.ok).and_then(|run| {
        run.problems.first().or(run.render_errors.first()).or(run.correct.errors.first()).cloned()
    }))
}

/// Questions waiting for a self-test: bank questions never checked, and ones the bank marks broken
/// that have not been looked at again.
pub fn unchecked(entries: &[Entry]) -> Vec<&Entry> {
    entries.iter().filter(|entry| !entry.mine && !entry.checked_here && matches!(entry.status, Status::NeedsCheck | Status::Broken)).collect()
}

/// Runs the self-test on each `(key, source)` with the engine, counting into `done` as it goes.
/// A question the engine cannot test at all is left out, to be tried again; a stop is asked for by
/// `stop` returning true. Results already in `checks` are kept.
pub fn run_checks(items: Vec<(String, String)>, engine: &str, done: &AtomicUsize, stop: &dyn Fn() -> bool, checks: &mut Checks) -> Result<(), String> {
    use super::author::{block_on_ready, resolve_engine, AuthorEngine, HttpEngine};
    let mut base = resolve_engine(engine)?;
    let mut since_save = 0;
    for (key, source) in items {
        if stop() { break; }
        let mut result = block_on_ready(HttpEngine { base: base.clone() }.selftest(&source, &super::engine::DEFAULT_SEEDS));
        // A question can take the engine down with it. Start it again and give the question one more try.
        if result.is_err() && engine == super::localengine::LOCAL { super::localengine::stop(); }
        if result.is_err() && let Ok(again) = resolve_engine(engine) {
            base = again;
            result = block_on_ready(HttpEngine { base: base.clone() }.selftest(&source, &super::engine::DEFAULT_SEEDS));
        }
        match result {
            Ok(result) => {
                let check = if result.fatal.is_some() || !result.pass { Check { pass: false, problem: first_problem(&result) } } else { Check { pass: true, problem: None } };
                checks.insert(key, check);
            }
            // The engine is not there at all: say so, rather than mark every question.
            Err(error) if done.load(Ordering::Relaxed) == 0 && checks.is_empty() => return Err(error),
            // One that takes the engine down again is Broken, so the button does not offer it again.
            Err(_) => { checks.insert(key, Check { pass: false, problem: Some("The checker stopped when it tried this question, twice.".into()) }); }
        }
        done.fetch_add(1, Ordering::Relaxed);
        since_save += 1;
        if since_save >= 100 { save_checks(checks)?; since_save = 0; }
    }
    save_checks(checks)
}

/// A question's code as MyOpenMath's "View Question Code" page shows it, copied for the library.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Fetched {
    pub cid: String,
    pub title: String,
    pub qtype: String,
    pub control: String,
    #[serde(default)]
    pub qcontrol: String,
    pub qtext: String,
    #[serde(default)]
    pub answer: String,
    #[serde(default)]
    pub solution: String,
    /// The image variables it uses (`$fractool`). Pictures are not copied with the code.
    #[serde(default)]
    pub images: Vec<String>,
    /// Seconds since 1970.
    #[serde(default)]
    pub fetched_at: u64,
}

impl Fetched {
    /// The question as a D.A.D question file. A separate question control and answer box (older
    /// questions have them) go after the common control and into the answer code.
    pub fn source(&self) -> String {
        let control = [self.control.trim(), self.qcontrol.trim()].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join("\n");
        super::MomQuestion {
            name: one_line(&self.title), qtype: self.qtype.clone(), control, qtext: self.qtext.clone(),
            answer_code: self.answer.clone(), solution: self.solution.clone(),
        }.emit()
    }
}

/// A description is one line in a question file, though MyOpenMath lets it run to several.
fn one_line(text: &str) -> String { text.split_whitespace().collect::<Vec<_>>().join(" ") }

/// What was copied from MyOpenMath, by question id, and the ids it would not show.
#[derive(Serialize, Deserialize, Default)]
pub struct FetchFile {
    #[serde(default)]
    pub questions: HashMap<String, Fetched>,
    /// Question id to why it was left (not allowed, not found).
    #[serde(default)]
    pub refused: HashMap<String, String>,
}

const FETCHED: &str = "mom/library-fetched.json";

pub fn load_fetched() -> FetchFile { crate::store::load_json(FETCHED).unwrap_or_default() }

pub fn save_fetched(file: &FetchFile) -> Result<(), String> { crate::store::save_json(FETCHED, file) }

/// Questions an assignment names that have not been copied yet: `(question id, course id)`.
pub fn to_copy(entries: &[Entry]) -> Vec<(String, String)> {
    entries.iter().filter(|entry| entry.source.is_empty() && entry.warning.is_none())
        .filter_map(|entry| Some((entry.qid.clone()?, entry.cid.clone()?))).collect()
}

const COPY_JS: &str = include_str!("library_fetch.js");

/// Copies each question's code from MyOpenMath through a signed-in page (read-only: it opens each
/// question's "View Question Code" page, as the teacher could), 25 at a time, keeping the results
/// as it goes. `done` counts questions finished. Stops early on `stop`, and with an error when
/// MyOpenMath asks to sign in.
pub fn copy_from_myopenmath(page: &mut impl super::poster::Page, items: Vec<(String, String)>, done: &AtomicUsize, stop: &dyn Fn() -> bool, file: &mut FetchFile) -> Result<(), String> {
    for chunk in items.chunks(25) {
        if stop() { break; }
        let ids = serde_json::to_string(chunk).map_err(|error| error.to_string())?;
        let reply = page.eval(&format!("({COPY_JS})({ids})"))?;
        let reply: serde_json::Value = serde_json::from_str(reply.as_str().ok_or("MyOpenMath gave no answer.")?).map_err(|error| error.to_string())?;
        // Whatever came before a sign-in prompt is kept.
        let courses: HashMap<&str, &str> = chunk.iter().map(|(qid, cid)| (qid.as_str(), cid.as_str())).collect();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
        let mut finished = 0;
        for (qid, value) in reply["out"].as_object().into_iter().flatten() {
            finished += 1;
            if let Some(why) = value["refused"].as_str() {
                file.refused.insert(qid.clone(), why.to_owned());
                continue;
            }
            let text = |key: &str| value[key].as_str().unwrap_or("").to_owned();
            let copy = Fetched {
                cid: courses.get(qid.as_str()).copied().unwrap_or("").to_owned(),
                title: text("title"), qtype: text("qtype"), control: text("control"), qcontrol: text("qcontrol"),
                qtext: text("qtext"), answer: text("answer"), solution: text("solution"),
                images: value["images"].as_array().into_iter().flatten().filter_map(|image| image.as_str().map(str::to_owned)).collect(),
                fetched_at: now,
            };
            file.refused.remove(qid);
            file.questions.insert(qid.clone(), copy);
        }
        done.fetch_add(finished, Ordering::Relaxed);
        save_fetched(file)?;
        if reply["login"].as_bool() == Some(true) { return Err("MyOpenMath asked to sign in. Sign in, then copy again.".into()); }
    }
    Ok(())
}

/// A question the teacher wrote in D.A.D.
pub struct Mine {
    /// The saved question's own id, which its labels are kept under. Empty when it has none.
    pub id: String,
    pub source: String,
    pub passed: bool,
    pub needs_check: bool,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Filter {
    pub query: String,
    pub book: String,
    pub topic: String,
    pub kind: String,
    pub level: String,
    pub used: String,
    pub status: String,
}

impl Filter {
    pub fn is_empty(&self) -> bool { *self == Filter::default() }

    pub fn matches(&self, entry: &Entry) -> bool {
        let has = |wanted: &str, values: &[String]| wanted.is_empty() || values.iter().any(|value| value == wanted);
        has(&self.book, &entry.books)
            && has(&self.level, &entry.levels)
            && has(&self.used, &entry.used_in)
            && (self.topic.is_empty() || entry.topic == self.topic)
            && (self.kind.is_empty() || entry.kind == self.kind)
            && (self.status.is_empty() || entry.status.label() == self.status)
            && self.query.to_lowercase().split_whitespace().all(|word| entry.haystack.contains(word))
    }
}

/// The values a filter offers, in the order a person counts: "Chapter 2" before "Chapter 10".
pub fn options<'a>(entries: &'a [Entry], pick: impl Fn(&'a Entry) -> Vec<&'a str>) -> Vec<&'a str> {
    let mut all: Vec<&str> = entries.iter().flat_map(pick).filter(|value| !value.is_empty()).collect::<BTreeSet<_>>().into_iter().collect();
    all.sort_by(|a, b| natural_cmp(a, b));
    all
}

pub(super) fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let split = |text: &str| {
        let digits = text.find(|c: char| c.is_ascii_digit());
        digits.map_or((text.to_lowercase(), None), |at| {
            let number: String = text[at..].chars().take_while(char::is_ascii_digit).collect();
            (text[..at].to_lowercase(), number.parse::<u64>().ok())
        })
    };
    split(a).cmp(&split(b)).then_with(|| a.cmp(b))
}

#[derive(Default, Clone)]
struct Usage {
    books: BTreeSet<String>,
    kinds: BTreeSet<String>,
    levels: BTreeSet<String>,
    sections: Vec<String>,
    chapters: BTreeSet<String>,
    lessons: BTreeSet<String>,
    /// The manifests it is in, so one reached by file and by id counts once.
    assignments: BTreeSet<String>,
}

impl Usage {
    fn merge(&mut self, other: &Usage) {
        self.books.extend(other.books.iter().cloned());
        self.kinds.extend(other.kinds.iter().cloned());
        self.levels.extend(other.levels.iter().cloned());
        self.assignments.extend(other.assignments.iter().cloned());
        self.chapters.extend(other.chapters.iter().cloned());
        self.lessons.extend(other.lessons.iter().cloned());
        for section in &other.sections { if !self.sections.contains(section) { self.sections.push(section.clone()); } }
    }
}

fn kind_label(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "hw" => "Homework",
        "practice" => "Practice",
        "group" => "Group",
        "ind" => "Individual",
        "lab" => "Lab",
        _ => return None,
    })
}

/// Level of a book or track, from what the bank and MyOpenMath say (read 2026-12-03):
/// - a college or high-school track in the bank, and the Integrated Math courses (period classes);
/// - Applied Finite Math: a weeks 1 to 13 course in the Butte College Canvas, college;
/// - Intro to Stats from bookSHelf: the current Intro to Stats classes are numbered by period, high school.
///
/// A book not named here has no level rather than a guess; the teacher sets those on the page.
fn level_of(slug: &str, track: &str) -> Option<&'static str> {
    match track {
        "college" => Some("College"),
        "high-school" => Some("High school"),
        _ if slug.starts_with("integrated-math") || slug == "introduction-to-stats-sh" => Some("High school"),
        _ if slug == "applied-finite-math" => Some("College"),
        _ => None,
    }
}

/// A question slot of an assignment that names a MyOpenMath question by id.
struct Slot {
    qid: String,
    cid: Option<String>,
    title: String,
    kind: String,
    file: Option<PathBuf>,
}

#[derive(Default)]
struct Manifests {
    by_path: HashMap<PathBuf, Usage>,
    by_qid: HashMap<String, Usage>,
    slots: Vec<Slot>,
}

fn book_usage(books_dir: &Path) -> Manifests {
    let registry = std::fs::read(books_dir.join("_books.json")).ok()
        .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok());
    let mut found = Manifests::default();
    let Ok(books) = std::fs::read_dir(books_dir) else { return found };
    for book in books.flatten().filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir())) {
        let slug = book.file_name().to_string_lossy().into_owned();
        if slug == "question-home" { continue; }
        let title = registry.as_ref().and_then(|value| value["books"].as_array())
            .and_then(|books| books.iter().find(|book| book["slug"].as_str() == Some(&slug)))
            .and_then(|book| book["title"].as_str())
            .map_or_else(|| bank_label(&slug), str::to_owned);
        walk_manifests(&book.path(), &book.path(), &slug, &title, &mut found);
    }
    found
}

fn text_or_number(value: &serde_json::Value) -> Option<String> {
    value.as_str().map(str::to_owned).or_else(|| value.as_u64().map(|number| number.to_string())).filter(|text| !text.trim().is_empty())
}

fn walk_manifests(root: &Path, dir: &Path, slug: &str, title: &str, found: &mut Manifests) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let path = entry.path();
        if kind.is_dir() {
            walk_manifests(root, &path, slug, title, found);
            continue;
        }
        if !kind.is_file() || path.extension().is_none_or(|ext| ext != "json") { continue; }
        let Ok(data) = std::fs::read(&path) else { continue };
        let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&data) else { continue };
        let Some(questions) = manifest["questions"].as_array() else { continue };
        let track = path.strip_prefix(root).ok().and_then(|rel| rel.components().next())
            .and_then(|part| part.as_os_str().to_str()).unwrap_or("");
        let level = level_of(slug, track);
        let used = manifest["kind"].as_str().and_then(kind_label);
        let manifest_id = path.strip_prefix(root.parent().unwrap_or(root)).unwrap_or(&path).to_string_lossy().into_owned();
        let name = manifest["name"].as_str().unwrap_or("").trim();
        let chapters: Vec<String> = chapters_named(name).into_iter().map(|number| chapter_label(title, number)).collect();
        let lesson = name.chars().next().is_some_and(|first| first.is_ascii_digit()).then(|| name.to_owned());
        let cid = text_or_number(&manifest["target"]["cid"]).or_else(|| text_or_number(&manifest["filing"]["cid"]));
        for question in questions {
            let file = question["file_path"].as_str().filter(|file| !file.is_empty());
            let qid = text_or_number(&question["qid"]);
            if file.is_none() && qid.is_none() { continue; }
            let mut here = Usage { assignments: BTreeSet::from([manifest_id.clone()]), ..Usage::default() };
            here.books.insert(title.to_owned());
            here.levels.extend(level.map(str::to_owned));
            here.chapters.extend(chapters.iter().cloned());
            here.lessons.extend(lesson.iter().cloned());
            here.kinds.extend(used.map(str::to_owned));
            if let Some(section) = question["sub_topic"].as_str().map(str::trim).filter(|text| !text.is_empty()) {
                here.sections.push(section.to_owned());
            }
            if let Some(file) = file { found.by_path.entry(PathBuf::from(file)).or_default().merge(&here); }
            if let Some(qid) = qid {
                found.by_qid.entry(qid.clone()).or_default().merge(&here);
                found.slots.push(Slot {
                    qid, cid: cid.clone(), file: file.map(PathBuf::from),
                    title: question["title"].as_str().unwrap_or("").trim().to_owned(),
                    kind: question["qtype"].as_str().unwrap_or("").trim().to_owned(),
                });
            }
        }
    }
}

/// How a book's chapter is written everywhere a chapter is named.
pub fn chapter_label(book: &str, chapter: u32) -> String { format!("{book}, chapter {chapter}") }

/// The chapters an assignment is named for: "Chapter 5 Group Test" is 5, "Chapter 4 and Chapter 7
/// Group Test" is 4 and 7, and a lesson such as "5.2 Solving Word Problems" is in 5. The bank's file
/// names are CPM's numbering, so the assignment's own name is what says which chapter it is.
fn chapters_named(name: &str) -> Vec<u32> {
    let lower = name.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '.').filter(|word| !word.is_empty()).collect();
    let mut found = Vec::new();
    if words.first() == Some(&"chapter") {
        for pair in words.windows(2) {
            if pair[0] == "chapter" && let Ok(number) = pair[1].trim_end_matches('.').parse::<u32>() { found.push(number); }
        }
    } else if let Some(first) = words.first() && first.contains('.') {
        let mut parts = first.trim_end_matches('.').split('.');
        if let (Some(chapter), Some(lesson)) = (parts.next(), parts.next()) && lesson.parse::<u32>().is_ok() && let Ok(number) = chapter.parse::<u32>() { found.push(number); }
    }
    found
}

/// The topic a question is filed under: its folder, and for Integrated Math 1 its chapter (the
/// number its file name starts with).
fn topic_of(path: &Path) -> String {
    let folder = path.parent().and_then(|dir| dir.components().nth(1)).and_then(|part| part.as_os_str().to_str());
    match folder {
        Some("im1") => {
            let stem = path.file_stem().and_then(|name| name.to_str()).unwrap_or("");
            let chapter = stem.split('-').next().filter(|first| !first.is_empty() && first.chars().all(|c| c.is_ascii_digit()));
            let chapter = chapter.filter(|_| stem.split('-').nth(1).is_some_and(|second| second.chars().next().is_some_and(|c| c.is_ascii_digit())));
            chapter.map_or_else(|| "Integrated Math 1, other".into(), |chapter| format!("Integrated Math 1, chapter {chapter}"))
        }
        Some("im3") => "Integrated Math 3".into(),
        Some(folder) => bank_label(folder),
        None => "General".into(),
    }
}

fn status_of(auto_graded: bool, passed: bool, checked: bool) -> Status {
    if !auto_graded { Status::NotAutoGraded } else if !passed { Status::Broken } else if checked { Status::Ready } else { Status::NeedsCheck }
}

/// A question an assignment names by MyOpenMath id that has no file in the bank: listed from what
/// the assignment says, and complete once its code has been copied.
fn mom_only(slot: &Slot, used: Usage, checks: &Checks, fetched: &FetchFile) -> Entry {
    let topic = used.books.iter().next().cloned().unwrap_or_else(|| "General".into());
    let section = used.sections.join(", ");
    let copy = fetched.questions.get(&slot.qid);
    let title = copy.map(|copy| copy.title.as_str()).filter(|title| !title.is_empty()).unwrap_or(&slot.title);
    let title = if title.trim().is_empty() { format!("MyOpenMath question {}", slot.qid) } else { one_line(title) };
    let kind = copy.map(|copy| copy.qtype.clone()).filter(|kind| !kind.is_empty()).or_else(|| Some(slot.kind.clone()).filter(|kind| !kind.is_empty())).unwrap_or_else(|| "?".into());
    let mut entry = Entry::new(title, section, String::new(), None, topic, kind, Status::InMyOpenMath, used, false, false);
    entry.qid = Some(slot.qid.clone());
    entry.cid = copy.map(|copy| copy.cid.clone()).or_else(|| slot.cid.clone());
    entry.key = check_key(&format!("qid:{}", slot.qid), "");
    entry.id = format!("qid:{}", slot.qid);
    if let Some(copy) = copy {
        let source = copy.source();
        let question = super::MomQuestion::parse(&source);
        entry.key = check_key(&format!("qid:{}", slot.qid), &source);
        entry.status = status_of(auto_graded_kind(&entry.kind), true, false);
        if let Some(check) = checks.get(&entry.key) {
            entry.status = if check.pass { Status::Ready } else { Status::Broken };
            entry.problem = check.problem.clone();
            entry.checked_here = true;
        }
        if !copy.images.is_empty() {
            entry.warning = Some(format!("It uses a picture ({}) that is not copied, so the copy shows without it.", copy.images.join(", ")));
        }
        entry.reusable = copy.images.is_empty() && auto_graded_kind(&entry.kind) && valid_reuse_question(&question);
        entry.source = source;
    } else if let Some(why) = fetched.refused.get(&slot.qid) {
        entry.warning = Some(format!("MyOpenMath would not show its code: {why}"));
    }
    entry
}

/// Every question in the bank at `index` (its `reference/question-index.json`) and in `mine`.
/// A bank that cannot be read is an error; a missing one is just My Questions.
pub fn load(index: Option<&Path>, mine: Vec<Mine>, checks: &Checks, fetched: &FetchFile) -> Result<Vec<Entry>, String> {
    let mut entries: Vec<Entry> = mine.into_iter().filter_map(|saved| {
        let question = super::MomQuestion::parse(&saved.source);
        if question.qtext.trim().is_empty() { return None; }
        let title = if question.name.trim().is_empty() { "Untitled question".to_owned() } else { question.name.clone() };
        let kind = question.qtype.clone();
        let usage = Usage { books: BTreeSet::from(["My Questions".to_owned()]), ..Usage::default() };
        let status = status_of(auto_graded_kind(&kind), saved.passed, !saved.needs_check);
        let reusable = valid_reuse_question(&question);
        let mut entry = Entry::new(title, String::new(), saved.source, None, "My Questions".into(), kind, status, usage, true, reusable);
        entry.key = check_key("mine", &entry.source);
        entry.id = if saved.id.is_empty() { String::new() } else { format!("mine:{}", saved.id) };
        Some(entry)
    }).collect();
    if let Some(index) = index {
        let (root, questions, rows) = read_question_index(index)?;
        let manifests = book_usage(&root.join("books"));
        let mut known_files: BTreeSet<PathBuf> = BTreeSet::new();
        let mut known_ids: BTreeSet<String> = BTreeSet::new();
        for row in rows {
            let Some(source) = read_indexed_source(&root, &questions, &row.path) else { continue };
            let question = super::MomQuestion::parse(&source);
            let title = if !row.desc.trim().is_empty() { row.desc.clone() } else if !question.name.trim().is_empty() {
                question.name.clone()
            } else {
                row.path.file_stem().and_then(|name| name.to_str()).map_or_else(|| "Untitled question".into(), bank_label)
            };
            let kind = if matches!(row.qtype.trim(), "" | "?") { question.qtype.clone() } else { row.qtype.clone() };
            let kind = if kind.trim().is_empty() { "?".to_owned() } else { kind };
            known_files.insert(row.path.clone());
            let qsetid = row.qsetid.as_ref().and_then(text_or_number);
            known_ids.extend(qsetid.clone());
            // Used by file, and by MyOpenMath id where an assignment names it only by id.
            let mut used = manifests.by_path.get(&row.path).cloned().unwrap_or_default();
            if let Some(qsetid) = &qsetid && let Some(by_id) = manifests.by_qid.get(qsetid) { used.merge(by_id); }
            if row.path.components().nth(1).is_some_and(|part| part.as_os_str() == "im1") { used.books.insert("Integrated Math 1".into()); }
            if row.path.components().nth(1).is_some_and(|part| part.as_os_str() == "im3") { used.books.insert("Integrated Math 3".into()); }
            if row.path.components().nth(1).is_some_and(|part| matches!(part.as_os_str().to_str(), Some("im1" | "im3"))) { used.levels.insert("High school".into()); }
            let section = used.sections.join(", ");
            let status = match row.health.as_str() {
                "BROKEN" => status_of(auto_graded_kind(&kind), false, true),
                "ok" => status_of(auto_graded_kind(&kind), true, true),
                _ => status_of(auto_graded_kind(&kind), true, false),
            };
            let reusable = auto_graded_kind(&row.qtype) && valid_reuse_question(&question);
            let key = check_key(&row.path.to_string_lossy(), &source);
            let mut entry = Entry::new(title, section, source, Some(row.path.clone()), topic_of(&row.path), kind, status, used, false, reusable);
            // The bank says "ok" and means it; for the rest, a self-test run here is newer than the index.
            if row.health != "ok" && entry.status != Status::NotAutoGraded && let Some(check) = checks.get(&key) {
                entry.status = if check.pass { Status::Ready } else { Status::Broken };
                entry.problem = check.problem.clone();
                entry.checked_here = true;
            }
            entry.key = key;
            entry.id = format!("bank:{}", row.path.to_string_lossy());
            entries.push(entry);
        }
        // A slot's id that the index reaches by its file is that row, not a question of its own.
        known_ids.extend(manifests.slots.iter().filter(|slot| slot.file.as_ref().is_some_and(|file| known_files.contains(file))).map(|slot| slot.qid.clone()));
        let mut listed: BTreeMap<&str, Slot> = BTreeMap::new();
        for slot in manifests.slots.iter().filter(|slot| !known_ids.contains(&slot.qid)) {
            // One question can be in several assignments; each says a little of what it is.
            let merged = listed.entry(slot.qid.as_str()).or_insert_with(|| Slot { qid: slot.qid.clone(), cid: None, title: String::new(), kind: String::new(), file: None });
            if merged.cid.is_none() { merged.cid.clone_from(&slot.cid); }
            if merged.title.is_empty() { merged.title.clone_from(&slot.title); }
            if merged.kind.is_empty() { merged.kind.clone_from(&slot.kind); }
        }
        for (qid, slot) in listed {
            entries.push(mom_only(&slot, manifests.by_qid.get(qid).cloned().unwrap_or_default(), checks, fetched));
        }
    }
    entries.sort_by_cached_key(|entry| entry.title.to_lowercase());
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(name: &str, qtype: &str) -> String {
        format!("// === NAME - DESCRIPTION: {name} ===\n// === SET QUESTION TYPE TO: {qtype} ===\n\n// === COMMON CONTROL ===\n$a = 2\n\n// === QUESTION TEXT ===\nWhat is `$a`? $answerbox\n\n// === ANSWER ===\n$solutionguide = 'Two.'\n")
    }

    /// A bank on disk: a `reference` index, `questions`, and `books` with manifests.
    fn bank(dir: &Path) -> PathBuf {
        let write = |path: &str, text: &str| {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("questions/sets/q1-subsets.php", &question("Subsets", "multipart"));
        write("questions/im1/1-10-substituting-values.php", &question("Substituting values", "number"));
        write("questions/im1/adding-terms.php", &question("Adding terms", "number"));
        write("questions/frq/essay.php", &question("Explain", "essay"));
        write("questions/stats/broken.php", &question("Broken one", "number"));
        write("reference/question-index.json", &serde_json::json!([
            {"path": "questions/sets/q1-subsets.php", "desc": "Subsets of a set", "qtype": "multipart", "used_by": [], "qsetid": null, "health": "ok"},
            {"path": "questions/im1/1-10-substituting-values.php", "desc": "", "qtype": "number", "used_by": [], "qsetid": null, "health": "unchecked"},
            {"path": "questions/im1/adding-terms.php", "desc": "Adding terms", "qtype": "number", "used_by": [], "qsetid": "777", "health": "ok"},
            {"path": "questions/frq/essay.php", "desc": "Explain", "qtype": "essay", "used_by": [], "qsetid": null, "health": "ok"},
            {"path": "questions/stats/broken.php", "desc": "Broken one", "qtype": "number", "used_by": [], "qsetid": null, "health": "BROKEN"},
            {"path": "questions/stats/missing.php", "desc": "No file", "qtype": "number", "used_by": [], "qsetid": null, "health": "ok"},
        ]).to_string());
        write("books/_books.json", r#"{"books":[{"slug":"applied-finite-math","title":"Applied Finite Math"},{"slug":"introduction-to-stats","title":"Introduction to Stats"}]}"#);
        write("books/applied-finite-math/hw/sets.json", r#"{"kind":"hw","questions":[{"file_path":"questions/sets/q1-subsets.php","sub_topic":"7.1 Sets"},{"file_path":"questions/sets/q1-subsets.php"}]}"#);
        write("books/introduction-to-stats/college/group/wk1.json", r#"{"kind":"group","questions":[{"file_path":"questions/sets/q1-subsets.php"},{"file_path":null,"qid":"1"}]}"#);
        write("books/introduction-to-stats/high-school/practice/p1.json", r#"{"kind":"practice","questions":[{"file_path":"questions/stats/broken.php"}]}"#);
        write("books/integrated-math-1/hw/a.json", r#"{"kind":"hw","questions":[{"file_path":"questions/im1/adding-terms.php"}]}"#);
        write("books/integrated-math-1/practice/b.json", r#"{"kind":"practice","target":{"cid":"42"},"questions":[{"file_path":null,"qid":"777","title":"Adding terms (id only)"}]}"#);
        write("books/integrated-math-3/lab/c.json", r#"{"kind":"lab","target":{"cid":"99"},"questions":[{"file_path":null,"qid":"555","title":"Only in MyOpenMath","qtype":"number","sub_topic":"2.1 Logs"}]}"#);
        write("books/integrated-math-3/practice/d.json", r#"{"kind":"practice","questions":[{"qid":555,"title":"Only in MyOpenMath"}]}"#);
        dir.join("reference/question-index.json")
    }

    fn entry<'a>(entries: &'a [Entry], title: &str) -> &'a Entry {
        entries.iter().find(|entry| entry.title == title).unwrap_or_else(|| panic!("no {title}: {:?}", entries.iter().map(|e| &e.title).collect::<Vec<_>>()))
    }

    #[test]
    fn a_question_knows_its_books_levels_uses_and_section() {
        let dir = tempfile::tempdir().unwrap();
        let entries = load(Some(&bank(dir.path())), Vec::new(), &Checks::new(), &FetchFile::default()).unwrap();
        let sets = entry(&entries, "Subsets of a set");
        assert_eq!(sets.books, ["Applied Finite Math", "Introduction to Stats"]);
        assert_eq!(sets.levels, ["College"]);
        assert_eq!(sets.used_in, ["Group", "Homework"]);
        assert_eq!(sets.section, "7.1 Sets");
        assert_eq!(sets.topic, "Sets");
        assert_eq!(sets.assignments, 2, "the same question twice in one assignment counts once");
        assert_eq!(sets.status, Status::Ready);
        let broken = entry(&entries, "Broken one");
        assert_eq!((broken.levels.as_slice(), broken.status), (["High school".to_owned()].as_slice(), Status::Broken));
    }

    #[test]
    fn an_assignment_is_in_the_chapter_its_name_says() {
        assert_eq!(chapters_named("Chapter 5 Group Test"), vec![5]);
        assert_eq!(chapters_named("Chapter 4 and Chapter 7 Group Test"), vec![4, 7]);
        assert_eq!(chapters_named("5.2 Solving Word Problems by Writing Equations"), vec![5]);
        assert_eq!(chapters_named("9.1.1 Solving Linear, One-Variable Inequalities"), vec![9]);
        assert!(chapters_named("Entering Answers").is_empty());
        assert!(chapters_named("Week 5 quiz").is_empty());
        assert_eq!(chapter_label("Integrated Math 1", 5), "Integrated Math 1, chapter 5");
    }

    #[test]
    fn integrated_math_files_get_a_chapter_the_course_and_a_level() {
        let dir = tempfile::tempdir().unwrap();
        let entries = load(Some(&bank(dir.path())), Vec::new(), &Checks::new(), &FetchFile::default()).unwrap();
        let first = entry(&entries, "Substituting values");
        assert_eq!(first.topic, "Integrated Math 1, chapter 1");
        assert_eq!(first.books, ["Integrated Math 1"]);
        assert_eq!(first.levels, ["High school"]);
        assert_eq!(first.status, Status::NeedsCheck);
        assert_eq!(entry(&entries, "Adding terms").topic, "Integrated Math 1, other");
    }

    #[test]
    fn a_self_test_here_settles_a_question_the_bank_never_checked() {
        let dir = tempfile::tempdir().unwrap();
        let index = bank(dir.path());
        let place = "questions/im1/1-10-substituting-values.php";
        let source = std::fs::read_to_string(dir.path().join(place)).unwrap();
        let mut checks = Checks::new();
        checks.insert(check_key(place, &source), Check { pass: false, problem: Some("part 1: no answer box".into()) });
        let entries = load(Some(&index), Vec::new(), &checks, &FetchFile::default()).unwrap();
        let first = entry(&entries, "Substituting values");
        assert_eq!((first.status, first.problem.as_deref(), first.checked_here), (Status::Broken, Some("part 1: no answer box"), true));
        assert_eq!(unchecked(&entries).len(), 1, "only the broken one the bank marked, not looked at again here (the id-only one has no code yet)");
        // Edited code is a different question: its old result no longer applies.
        std::fs::write(dir.path().join(place), format!("{source}\n// edited\n")).unwrap();
        let entries = load(Some(&index), Vec::new(), &checks, &FetchFile::default()).unwrap();
        assert_eq!(entry(&entries, "Substituting values").status, Status::NeedsCheck);
        // The bank's own "ok" is not overruled.
        checks.insert(check_key("questions/im1/adding-terms.php", &std::fs::read_to_string(dir.path().join("questions/im1/adding-terms.php")).unwrap()), Check { pass: false, problem: None });
        assert_eq!(entry(&load(Some(&index), Vec::new(), &checks, &FetchFile::default()).unwrap(), "Adding terms").status, Status::Ready);
    }

    #[test]
    fn a_question_an_assignment_names_only_by_id_is_listed_once_or_joined_to_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let index = bank(dir.path());
        let entries = load(Some(&index), Vec::new(), &Checks::new(), &FetchFile::default()).unwrap();
        // 777 is the file "Adding terms" under another name: no row of its own, and it gains that use.
        assert_eq!(entries.iter().filter(|entry| entry.qid.as_deref() == Some("777")).count(), 0);
        let terms = entry(&entries, "Adding terms");
        assert_eq!(terms.used_in, ["Homework", "Practice"]);
        assert_eq!(terms.assignments, 2);
        // 555 is in two assignments but is one question.
        let only = entry(&entries, "Only in MyOpenMath");
        assert_eq!((only.status, only.qid.as_deref(), only.cid.as_deref(), only.source.is_empty()), (Status::InMyOpenMath, Some("555"), Some("99"), true));
        assert_eq!((only.books.as_slice(), only.topic.as_str(), only.section.as_str(), only.assignments), (["Integrated Math 3".to_owned()].as_slice(), "Integrated Math 3", "2.1 Logs", 2));
        assert_eq!(only.used_in, ["Lab", "Practice"]);
        assert_eq!(only.levels, ["High school"]);
    }

    #[test]
    fn copied_code_makes_a_full_question_and_a_picture_is_flagged() {
        let dir = tempfile::tempdir().unwrap();
        let index = bank(dir.path());
        let mut fetched = FetchFile::default();
        fetched.questions.insert("555".into(), Fetched {
            cid: "99".into(), title: "Only in MyOpenMath".into(), qtype: "number".into(),
            control: "$a = 2\n$answer = $a".into(), qtext: "What is `$a`? $answerbox".into(), images: vec!["$fractool".into()], ..Fetched::default()
        });
        fetched.refused.insert("999".into(), "not allowed".into());
        let entries = load(Some(&index), Vec::new(), &Checks::new(), &fetched).unwrap();
        let copy = entry(&entries, "Only in MyOpenMath");
        assert_eq!(copy.status, Status::NeedsCheck);
        assert!(copy.source.contains("What is `$a`?"));
        assert!(!copy.reusable, "a question with a picture that is not copied is not offered for reuse");
        assert!(copy.warning.as_deref().is_some_and(|text| text.contains("$fractool")));
        assert_eq!(unchecked(&entries).len(), 3, "the copied one, the broken one and the one the bank never checked");
        // The copy's self-test result is found under its id and code.
        let mut checks = Checks::new();
        checks.insert(copy.key.clone(), Check { pass: true, problem: None });
        assert_eq!(entry(&load(Some(&index), Vec::new(), &checks, &fetched).unwrap(), "Only in MyOpenMath").status, Status::Ready);
    }

    /// A page that answers the copy script with what MyOpenMath would have shown.
    struct Shown(Vec<String>);
    impl super::super::poster::Page for Shown {
        fn navigate(&mut self, _: &str) -> Result<(), String> { Ok(()) }
        fn eval(&mut self, js: &str) -> Result<serde_json::Value, String> {
            assert!(js.contains("moddataset.php?id="), "asks for the question code page");
            Ok(serde_json::Value::String(self.0.remove(0)))
        }
        fn wait_for(&mut self, _: &str, _: std::time::Duration) -> Result<bool, String> { Ok(true) }
        fn url(&mut self) -> String { String::new() }
    }

    #[test]
    fn copying_keeps_what_came_before_a_sign_in_prompt_and_what_was_refused() {
        let reply = serde_json::json!({"login": false, "out": {
            "11": {"title": "Slope", "qtype": "number", "control": "$answer = 2", "qcontrol": "", "qtext": "What? $answerbox", "answer": "", "solution": "", "images": ["$pic"]},
            "12": {"refused": "You do not have access"},
        }}).to_string();
        let stopped = serde_json::json!({"login": true, "out": {
            "13": {"title": "Next", "qtype": "number", "control": "$answer = 3", "qcontrol": "", "qtext": "Again? $answerbox", "answer": "", "solution": "", "images": []},
        }}).to_string();
        let items: Vec<(String, String)> = (11..=13 + 25).map(|id| (id.to_string(), "7".into())).collect();
        let done = AtomicUsize::new(0);
        let mut file = FetchFile::default();
        let mut page = Shown(vec![reply, stopped]);
        let result = copy_from_myopenmath(&mut page, items, &done, &|| false, &mut file);
        assert!(result.unwrap_err().contains("sign in"));
        assert_eq!(done.load(Ordering::Relaxed), 3);
        let slope = &file.questions["11"];
        assert_eq!((slope.title.as_str(), slope.cid.as_str(), slope.images.as_slice()), ("Slope", "7", ["$pic".to_owned()].as_slice()));
        assert!(file.questions.contains_key("13") && !file.questions.contains_key("12"));
        assert_eq!(file.refused["12"], "You do not have access");
        assert!(slope.source().contains("What? $answerbox"));
    }

    #[test]
    fn essays_are_not_auto_graded_and_a_missing_file_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let entries = load(Some(&bank(dir.path())), Vec::new(), &Checks::new(), &FetchFile::default()).unwrap();
        assert_eq!(entry(&entries, "Explain").status, Status::NotAutoGraded);
        assert!(entries.iter().all(|entry| entry.title != "No file"));
        assert_eq!(entries.len(), 7, "the five with files, and two only in MyOpenMath");
        assert!(entries.iter().all(|entry| entry.id.starts_with("bank:") || entry.id.starts_with("qid:")));
        let mut ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), entries.len(), "no two questions share an id");
    }

    #[test]
    fn my_questions_are_in_the_library_too() {
        let mine = vec![
            Mine { id: "abc".into(), source: question("Slope from two points", "number"), passed: true, needs_check: false },
            Mine { id: String::new(), source: question("Half done", "number"), passed: false, needs_check: false },
            Mine { id: String::new(), source: String::new(), passed: true, needs_check: false },
        ];
        let entries = load(None, mine, &Checks::new(), &FetchFile::default()).unwrap();
        assert_eq!(entries.len(), 2, "an empty one is left out");
        assert_eq!(entry(&entries, "Slope from two points").id, "mine:abc");
        let slope = entry(&entries, "Slope from two points");
        assert!(slope.mine && slope.path.is_none());
        assert_eq!((slope.books.as_slice(), slope.status), (["My Questions".to_owned()].as_slice(), Status::Ready));
        assert_eq!(entry(&entries, "Half done").status, Status::Broken);
    }

    #[test]
    fn filters_combine_and_search_reads_every_field() {
        let dir = tempfile::tempdir().unwrap();
        let entries = load(Some(&bank(dir.path())), Vec::new(), &Checks::new(), &FetchFile::default()).unwrap();
        let find = |filter: Filter| entries.iter().filter(|entry| filter.matches(entry)).map(|entry| entry.title.as_str()).collect::<Vec<_>>();
        assert_eq!(find(Filter { level: "College".into(), ..Filter::default() }), ["MyOpenMath question 1", "Subsets of a set"], "the college track's id-only question is college too");
        assert_eq!(find(Filter { used: "Homework".into(), book: "Integrated Math 1".into(), ..Filter::default() }), ["Adding terms"]);
        assert_eq!(find(Filter { status: "Broken".into(), ..Filter::default() }), ["Broken one"]);
        assert_eq!(find(Filter { query: "7.1 SETS".into(), ..Filter::default() }), ["Subsets of a set"]);
        assert_eq!(find(Filter { query: "applied subsets".into(), kind: "multipart".into(), ..Filter::default() }), ["Subsets of a set"]);
        assert!(find(Filter { level: "College".into(), status: "Broken".into(), ..Filter::default() }).is_empty());
        assert_eq!(find(Filter::default()).len(), entries.len());
    }

    /// What a chapter's test can reuse in the real bank: counts only. `-- --ignored the_real_chapter_pool`.
    #[test]
    #[ignore]
    fn the_real_chapter_pool() {
        crate::store::init(Box::new(crate::store::FsBackend::from_env()));
        let index = super::super::ebook::steve_index().expect("steve-desktop beside this repo");
        for chapter in [0, 1, 2, 3, 4, 5, 6, 7, 8] {
            let pool = super::super::ebook::chapter_pool(Some(&index), Vec::new(), "Integrated Math 1", chapter, Some(super::super::testrequest::Kind::Group), &[]).unwrap();
            println!("chapter {chapter}: {} reusable, {} shown to the AI, {} lessons: {}", pool.available, pool.candidates.len(), pool.lessons.len(), pool.lessons.iter().take(4).cloned().collect::<Vec<_>>().join(" | "));
        }
    }

    /// The real bank, when it is beside this repo: counts only, to see the filters have something to offer.
    #[test]
    #[ignore]
    fn the_real_bank_loads() {
        let index = super::super::ebook::steve_index().expect("steve-desktop beside this repo");
        let started = std::time::Instant::now();
        let entries = load(Some(&index), Vec::new(), &load_checks(), &load_fetched()).unwrap();
        println!("{} questions in {:?}", entries.len(), started.elapsed());
        for (name, values) in [
            ("books", options(&entries, |e| e.books.iter().map(String::as_str).collect())),
            ("levels", options(&entries, |e| e.levels.iter().map(String::as_str).collect())),
            ("used", options(&entries, |e| e.used_in.iter().map(String::as_str).collect())),
            ("topics", options(&entries, |e| vec![e.topic.as_str()])),
            ("kinds", options(&entries, |e| vec![e.kind.as_str()])),
        ] {
            println!("{name} ({}): {}", values.len(), values.iter().take(14).copied().collect::<Vec<_>>().join(" | "));
        }
        for status in ["Ready", "Needs check", "Broken", "Not auto-graded", "In MyOpenMath only"] {
            println!("{status}: {}", entries.iter().filter(|e| e.status.label() == status).count());
        }
        println!("no book: {}, no level: {}", entries.iter().filter(|e| e.books.is_empty()).count(), entries.iter().filter(|e| e.levels.is_empty()).count());
    }

    /// Runs the self-test over the real bank's unchecked questions and keeps the results in the real
    /// store, the same as the Library page's button. Only when asked for: `-- --ignored check_the_real_bank`.
    #[test]
    #[ignore]
    fn check_the_real_bank() {
        // Tests write to a scratch store; this one is meant to reach the real one.
        crate::store::init(Box::new(crate::store::FsBackend::from_env()));
        println!("store: {}", crate::store::store_dir().display());
        let index = super::super::ebook::steve_index().expect("steve-desktop beside this repo");
        let entries = load(Some(&index), Vec::new(), &load_checks(), &load_fetched()).unwrap();
        println!("fetched {}", entries.iter().filter(|entry| entry.qid.is_some() && !entry.source.is_empty()).count());
        let waiting = unchecked(&entries);
        println!("{} waiting", waiting.len());
        let items: Vec<(String, String)> = waiting.iter().map(|entry| (entry.key.clone(), entry.source.clone())).collect();
        let done = AtomicUsize::new(0);
        let mut checks = load_checks();
        let started = std::time::Instant::now();
        run_checks(items, "local", &done, &|| false, &mut checks).unwrap();
        println!("checked {} in {:?}", done.load(Ordering::Relaxed), started.elapsed());
        let after = load(Some(&index), Vec::new(), &load_checks(), &load_fetched()).unwrap();
        for status in ["Ready", "Needs check", "Broken", "Not auto-graded"] {
            println!("{status}: {}", after.iter().filter(|entry| entry.status.label() == status).count());
        }
        for entry in after.iter().filter(|entry| entry.checked_here && entry.status == Status::Broken).take(5) {
            println!("broken: {} | {}", entry.title, entry.problem.as_deref().unwrap_or("?"));
        }
    }

    #[test]
    fn options_count_the_way_a_person_does() {
        let dir = tempfile::tempdir().unwrap();
        let mut entries = load(Some(&bank(dir.path())), Vec::new(), &Checks::new(), &FetchFile::default()).unwrap();
        for (i, chapter) in ["Chapter 10", "Chapter 2", "Chapter 1"].iter().enumerate() { entries[i].topic = (*chapter).into(); }
        let topics = options(&entries[..3], |entry| vec![entry.topic.as_str()]);
        assert_eq!(topics, ["Chapter 1", "Chapter 2", "Chapter 10"]);
    }
}
