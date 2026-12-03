//! The question library: every question in the S.T.E.V.E. bank and in My Questions, with what a teacher
//! filters by (book, topic, type, level, where it is used, status). Reads files; no UI.
//!
//! The picker that reuses a question in a worksheet is this list with its reuse rule on top
//! (`ebook::proposal_bank`), so the two never disagree about which book a question is in.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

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
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Ready => "Ready",
            Status::NeedsCheck => "Needs check",
            Status::Broken => "Broken",
            Status::NotAutoGraded => "Not auto-graded",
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
    /// How many assignments hold it.
    pub assignments: usize,
    pub mine: bool,
    /// Can stand in for a question in a worksheet (the picker's rule).
    pub reusable: bool,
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
            assignments: usage.assignments, mine, reusable, haystack,
        }
    }
}

/// A question the teacher wrote in D.A.D.
pub struct Mine {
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

fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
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
    assignments: usize,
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

fn book_usage(books_dir: &Path) -> HashMap<PathBuf, Usage> {
    let registry = std::fs::read(books_dir.join("_books.json")).ok()
        .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok());
    let mut usage: HashMap<PathBuf, Usage> = HashMap::new();
    let Ok(books) = std::fs::read_dir(books_dir) else { return usage };
    for book in books.flatten().filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir())) {
        let slug = book.file_name().to_string_lossy().into_owned();
        if slug == "question-home" { continue; }
        let title = registry.as_ref().and_then(|value| value["books"].as_array())
            .and_then(|books| books.iter().find(|book| book["slug"].as_str() == Some(&slug)))
            .and_then(|book| book["title"].as_str())
            .map_or_else(|| bank_label(&slug), str::to_owned);
        walk_manifests(&book.path(), &book.path(), &slug, &title, &mut usage);
    }
    usage
}

fn walk_manifests(root: &Path, dir: &Path, slug: &str, title: &str, usage: &mut HashMap<PathBuf, Usage>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let path = entry.path();
        if kind.is_dir() {
            walk_manifests(root, &path, slug, title, usage);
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
        let mut seen = BTreeSet::new();
        for question in questions {
            let Some(file) = question["file_path"].as_str() else { continue };
            let item = usage.entry(PathBuf::from(file)).or_default();
            item.books.insert(title.to_owned());
            item.levels.extend(level.map(str::to_owned));
            item.kinds.extend(used.map(str::to_owned));
            if let Some(section) = question["sub_topic"].as_str().map(str::trim).filter(|text| !text.is_empty())
                && !item.sections.iter().any(|known| known == section)
            {
                item.sections.push(section.to_owned());
            }
            if seen.insert(file.to_owned()) { item.assignments += 1; }
        }
    }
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

/// Every question in the bank at `index` (its `reference/question-index.json`) and in `mine`.
/// A bank that cannot be read is an error; a missing one is just My Questions.
pub fn load(index: Option<&Path>, mine: Vec<Mine>) -> Result<Vec<Entry>, String> {
    let mut entries: Vec<Entry> = mine.into_iter().filter_map(|saved| {
        let question = super::MomQuestion::parse(&saved.source);
        if question.qtext.trim().is_empty() { return None; }
        let title = if question.name.trim().is_empty() { "Untitled question".to_owned() } else { question.name.clone() };
        let kind = question.qtype.clone();
        let usage = Usage { books: BTreeSet::from(["My Questions".to_owned()]), ..Usage::default() };
        let status = status_of(auto_graded_kind(&kind), saved.passed, !saved.needs_check);
        let reusable = valid_reuse_question(&question);
        Some(Entry::new(title, String::new(), saved.source, None, "My Questions".into(), kind, status, usage, true, reusable))
    }).collect();
    if let Some(index) = index {
        let (root, questions, rows) = read_question_index(index)?;
        let usage = book_usage(&root.join("books"));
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
            let mut used = usage.get(&row.path).cloned().unwrap_or_default();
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
            entries.push(Entry::new(title, section, source, Some(row.path.clone()), topic_of(&row.path), kind, status, used, false, reusable));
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
            {"path": "questions/im1/adding-terms.php", "desc": "Adding terms", "qtype": "number", "used_by": [], "qsetid": null, "health": "ok"},
            {"path": "questions/frq/essay.php", "desc": "Explain", "qtype": "essay", "used_by": [], "qsetid": null, "health": "ok"},
            {"path": "questions/stats/broken.php", "desc": "Broken one", "qtype": "number", "used_by": [], "qsetid": null, "health": "BROKEN"},
            {"path": "questions/stats/missing.php", "desc": "No file", "qtype": "number", "used_by": [], "qsetid": null, "health": "ok"},
        ]).to_string());
        write("books/_books.json", r#"{"books":[{"slug":"applied-finite-math","title":"Applied Finite Math"},{"slug":"introduction-to-stats","title":"Introduction to Stats"}]}"#);
        write("books/applied-finite-math/hw/sets.json", r#"{"kind":"hw","questions":[{"file_path":"questions/sets/q1-subsets.php","sub_topic":"7.1 Sets"},{"file_path":"questions/sets/q1-subsets.php"}]}"#);
        write("books/introduction-to-stats/college/group/wk1.json", r#"{"kind":"group","questions":[{"file_path":"questions/sets/q1-subsets.php"},{"file_path":null,"qid":"1"}]}"#);
        write("books/introduction-to-stats/high-school/practice/p1.json", r#"{"kind":"practice","questions":[{"file_path":"questions/stats/broken.php"}]}"#);
        write("books/integrated-math-1/hw/a.json", r#"{"kind":"hw","questions":[{"file_path":"questions/im1/adding-terms.php"}]}"#);
        dir.join("reference/question-index.json")
    }

    fn entry<'a>(entries: &'a [Entry], title: &str) -> &'a Entry {
        entries.iter().find(|entry| entry.title == title).unwrap_or_else(|| panic!("no {title}: {:?}", entries.iter().map(|e| &e.title).collect::<Vec<_>>()))
    }

    #[test]
    fn a_question_knows_its_books_levels_uses_and_section() {
        let dir = tempfile::tempdir().unwrap();
        let entries = load(Some(&bank(dir.path())), Vec::new()).unwrap();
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
    fn integrated_math_files_get_a_chapter_the_course_and_a_level() {
        let dir = tempfile::tempdir().unwrap();
        let entries = load(Some(&bank(dir.path())), Vec::new()).unwrap();
        let first = entry(&entries, "Substituting values");
        assert_eq!(first.topic, "Integrated Math 1, chapter 1");
        assert_eq!(first.books, ["Integrated Math 1"]);
        assert_eq!(first.levels, ["High school"]);
        assert_eq!(first.status, Status::NeedsCheck);
        assert_eq!(entry(&entries, "Adding terms").topic, "Integrated Math 1, other");
    }

    #[test]
    fn essays_are_not_auto_graded_and_a_missing_file_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let entries = load(Some(&bank(dir.path())), Vec::new()).unwrap();
        assert_eq!(entry(&entries, "Explain").status, Status::NotAutoGraded);
        assert!(entries.iter().all(|entry| entry.title != "No file"));
        assert_eq!(entries.len(), 5);
    }

    #[test]
    fn my_questions_are_in_the_library_too() {
        let mine = vec![
            Mine { source: question("Slope from two points", "number"), passed: true, needs_check: false },
            Mine { source: question("Half done", "number"), passed: false, needs_check: false },
            Mine { source: String::new(), passed: true, needs_check: false },
        ];
        let entries = load(None, mine).unwrap();
        assert_eq!(entries.len(), 2, "an empty one is left out");
        let slope = entry(&entries, "Slope from two points");
        assert!(slope.mine && slope.path.is_none());
        assert_eq!((slope.books.as_slice(), slope.status), (["My Questions".to_owned()].as_slice(), Status::Ready));
        assert_eq!(entry(&entries, "Half done").status, Status::Broken);
    }

    #[test]
    fn filters_combine_and_search_reads_every_field() {
        let dir = tempfile::tempdir().unwrap();
        let entries = load(Some(&bank(dir.path())), Vec::new()).unwrap();
        let find = |filter: Filter| entries.iter().filter(|entry| filter.matches(entry)).map(|entry| entry.title.as_str()).collect::<Vec<_>>();
        assert_eq!(find(Filter { level: "College".into(), ..Filter::default() }), ["Subsets of a set"]);
        assert_eq!(find(Filter { used: "Homework".into(), book: "Integrated Math 1".into(), ..Filter::default() }), ["Adding terms"]);
        assert_eq!(find(Filter { status: "Broken".into(), ..Filter::default() }), ["Broken one"]);
        assert_eq!(find(Filter { query: "7.1 SETS".into(), ..Filter::default() }), ["Subsets of a set"]);
        assert_eq!(find(Filter { query: "applied subsets".into(), kind: "multipart".into(), ..Filter::default() }), ["Subsets of a set"]);
        assert!(find(Filter { level: "College".into(), status: "Broken".into(), ..Filter::default() }).is_empty());
        assert_eq!(find(Filter::default()).len(), entries.len());
    }

    /// The real bank, when it is beside this repo: counts only, to see the filters have something to offer.
    #[test]
    #[ignore]
    fn the_real_bank_loads() {
        let index = super::super::ebook::steve_index().expect("steve-desktop beside this repo");
        let started = std::time::Instant::now();
        let entries = load(Some(&index), Vec::new()).unwrap();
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
        for status in ["Ready", "Needs check", "Broken", "Not auto-graded"] {
            println!("{status}: {}", entries.iter().filter(|e| e.status.label() == status).count());
        }
        println!("no book: {}, no level: {}", entries.iter().filter(|e| e.books.is_empty()).count(), entries.iter().filter(|e| e.levels.is_empty()).count());
    }

    #[test]
    fn options_count_the_way_a_person_does() {
        let dir = tempfile::tempdir().unwrap();
        let mut entries = load(Some(&bank(dir.path())), Vec::new()).unwrap();
        for (i, chapter) in ["Chapter 10", "Chapter 2", "Chapter 1"].iter().enumerate() { entries[i].topic = (*chapter).into(); }
        let topics = options(&entries[..3], |entry| vec![entry.topic.as_str()]);
        assert_eq!(topics, ["Chapter 1", "Chapter 2", "Chapter 10"]);
    }
}
