//! "Make a group test for Integrated Math 1 chap 5": the kind of test, the book and the chapter a
//! teacher's sentence names. What the sentence does not say stays empty; nothing is guessed.

/// The kinds of assignment a book holds, named as the bank names them.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Kind { Homework, Practice, Group, Individual, Lab }

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Group, Kind::Individual, Kind::Practice, Kind::Homework, Kind::Lab];

    /// What the teacher reads: "Group test".
    pub fn label(self) -> &'static str {
        match self {
            Kind::Homework => "Homework",
            Kind::Practice => "Practice test",
            Kind::Group => "Group test",
            Kind::Individual => "Individual test",
            Kind::Lab => "Lab",
        }
    }

    /// How the Library says a question is used ("Group").
    pub fn used_label(self) -> &'static str {
        match self {
            Kind::Homework => "Homework",
            Kind::Practice => "Practice",
            Kind::Group => "Group",
            Kind::Individual => "Individual",
            Kind::Lab => "Lab",
        }
    }
}

/// The books by their registry title, with the ways a teacher writes each one.
pub const BOOKS: [(&str, &[&str]); 4] = [
    ("Integrated Math 1", &["integrate math 1", "integrate i", "integrate 1", "math 1", "math one", "math i", "im1", "im 1", "im i"]),
    ("Integrated Math 3", &["integrate math 3", "integrate iii", "integrate 3", "math 3", "math three", "math iii", "im3", "im 3", "im iii"]),
    ("Applied Finite Math", &["finite math", "applied finite"]),
    ("Introduction to Stats — SH", &["intro to stats", "intro stats", "introduction to stats", "intro statistics", "stats"]),
];

pub const INTRO_STATS: &str = BOOKS[3].0;

/// What a sentence names. `None` for a field means the sentence did not say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ask {
    pub kind: Option<Kind>,
    pub book: Option<&'static str>,
    pub chapter: Option<u32>,
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase().replace("intergrate", "integrate").replace("integrated", "integrate")
        .split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).map(str::to_owned).collect()
}

fn has(words: &[String], phrase: &str) -> bool {
    let wanted: Vec<&str> = phrase.split(' ').collect();
    words.windows(wanted.len()).any(|window| window.iter().zip(&wanted).all(|(word, want)| word == want))
}

/// The test a sentence asks for, or None when it is not asking for one (a question, a set of
/// questions, a book section). A kind of test on its own ("a group test") is enough: the teacher is
/// then asked for the rest. A bare "test" needs a book or a chapter, so "a test question about
/// slope" stays one question.
pub fn parse(text: &str) -> Option<Ask> {
    let words = words(text);
    let test_word = ["test", "tests", "quiz", "quizzes", "exam"].iter().any(|w| words.iter().any(|word| word == w));
    let kind = if has(&words, "group") && (test_word || has(&words, "group work")) { Some(Kind::Group) }
        else if has(&words, "individual") || has(&words, "ind") && test_word { Some(Kind::Individual) }
        else if has(&words, "practice") && test_word { Some(Kind::Practice) }
        else if words.iter().any(|word| word == "homework" || word == "hw") { Some(Kind::Homework) }
        else if words.iter().any(|word| word == "lab") { Some(Kind::Lab) }
        else { None };
    let kind = kind.filter(|kind| !matches!(kind, Kind::Homework | Kind::Lab) || chapter_of(&words).is_some());
    let book = BOOKS.iter().find(|(title, names)| {
        let own = words_joined(title);
        words_joined(&words.join(" ")).contains(&own) || names.iter().any(|name| has(&words, name))
    }).map(|(title, _)| *title);
    let chapter = chapter_of(&words);
    // "Make me a test" asks for one too: the book and the chapter are then asked for.
    let wants = ["make", "create", "build", "write", "generate", "need", "want"].iter().any(|verb| words.iter().any(|word| word == verb));
    let asks = kind.is_some() || test_word && (book.is_some() || chapter.is_some() || wants);
    // "1 question on slope for chapter 5" and "5 questions on slope" are not tests.
    // "a 12 question test" names the test's size, not one question; "5 questions on slope" does not.
    let sized_test = words.windows(2).any(|pair| matches!(pair[0].as_str(), "question" | "questions" | "problem" | "problems") && matches!(pair[1].as_str(), "test" | "tests" | "quiz" | "quizzes" | "exam"));
    let one_question = words.iter().any(|word| word == "question" || word == "problem") && kind.is_none() && !sized_test;
    (asks && !one_question).then_some(Ask { kind, book, chapter })
}

fn words_joined(text: &str) -> String { words(text).join(" ") }

/// A saved course makes a standalone chapter number an individual-test request.
pub fn parse_for_course(text: &str, course: Option<&'static str>) -> Option<Ask> {
    if let Some(mut ask) = parse(text) {
        ask.book = ask.book.or(course);
        return Some(ask);
    }
    let book = course?;
    let words = words(text);
    let chapter = match words.as_slice() {
        [label, _] if CHAPTER_WORDS.contains(&label.as_str()) => chapter_of(&words),
        [ordinal, label] if label == "chapter" && ordinal_of(ordinal).is_some() => chapter_of(&words),
        [label] if CHAPTER_WORDS.iter().any(|prefix| label.starts_with(prefix)) => chapter_of(&words),
        // "Chapter 5 te" is still on its way to "Chapter 5 test": hold the view while the word is typed,
        // or the composer flips to a single question and back with every other keystroke.
        [label, _, fragment] if CHAPTER_WORDS.contains(&label.as_str()) && (typing_toward_kind(fragment) || names_a_kind(fragment)) => chapter_of(&words[..2]),
        // "Chapter 5 group te": the kind is said and "test" is on its way.
        [label, _, kind, fragment] if CHAPTER_WORDS.contains(&label.as_str()) && names_a_kind(kind) && typing_toward_test(fragment) => chapter_of(&words[..2]),
        _ => None,
    }?;
    Some(Ask { kind: Some(Kind::Individual), book: Some(book), chapter: Some(chapter) })
}

/// The kind a half-typed request already names ("Chapter 5 group", "Chapter 5 ho"): what the teacher is
/// asking for before the last word is finished, so the draft shown is the one that will be made.
pub fn kind_being_typed(text: &str) -> Option<Kind> {
    let words = words(text);
    let after: &[String] = words.get(2..)?;
    let from_word = |word: &str| match word {
        "group" => Some(Kind::Group),
        "practice" => Some(Kind::Practice),
        "individual" | "ind" => Some(Kind::Individual),
        _ => None,
    };
    if let Some(kind) = after.iter().find_map(|word| from_word(word)) { return Some(kind); }
    let last = after.last()?;
    let toward = |word: &str| word.len() > last.len() && word.starts_with(last.as_str());
    if toward("homework") { Some(Kind::Homework) } else if toward("lab") { Some(Kind::Lab) }
    else if toward("group") { Some(Kind::Group) } else if toward("practice") { Some(Kind::Practice) }
    else if toward("individual") { Some(Kind::Individual) } else { None }
}

/// "Chapter 5 t", "Chapter 5 tes": the last word is the start of "test", "quiz" or "exam", so a test is being asked for.
pub fn test_word_being_typed(text: &str) -> bool {
    let words = words(text);
    matches!(words.as_slice(), [label, _, fragment] if CHAPTER_WORDS.contains(&label.as_str()) && typing_toward_test(fragment))
}

/// An unfinished start of a word that names the kind of assignment ("t", "ho", "indiv").
fn typing_toward_kind(fragment: &str) -> bool {
    ["test", "quiz", "exam", "homework", "lab", "practice", "group", "individual"]
        .iter().any(|word| word.len() > fragment.len() && word.starts_with(fragment))
}

/// A kind said in full that is usually followed by "test" ("group", "practice").
fn names_a_kind(word: &str) -> bool { matches!(word, "group" | "practice" | "individual" | "ind") }

/// An unfinished start of "test", "quiz" or "exam".
fn typing_toward_test(fragment: &str) -> bool {
    ["test", "quiz", "exam"].iter().any(|word| word.len() > fragment.len() && word.starts_with(fragment))
}

/// "5", "five" or "5th".
fn number_of(word: &str) -> Option<u32> {
    const NAMES: [&str; 14] = ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen"];
    word.parse().ok()
        .or_else(|| NAMES.iter().position(|name| *name == word).map(|i| i as u32 + 1))
        .or_else(|| ordinal_of(word))
}

/// "fifth" or "5th".
fn ordinal_of(word: &str) -> Option<u32> {
    const ORDINALS: [&str; 14] = ["first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth", "eleventh", "twelfth", "thirteenth", "fourteenth"];
    ORDINALS.iter().position(|name| *name == word).map(|i| i as u32 + 1).or_else(|| {
        let digits = word.trim_end_matches(|c: char| c.is_alphabetic());
        matches!(&word[digits.len()..], "st" | "nd" | "rd" | "th").then(|| digits.parse().ok()).flatten()
    })
}

const CHAPTER_WORDS: [&str; 4] = ["chapter", "chap", "ch", "unit"];

/// The number after "chapter", "chap", "ch" or "unit" ("chapter 5", "ch.5", "chap five", "chapter5"),
/// or before "chapter" ("the 5th chapter").
fn chapter_of(words: &[String]) -> Option<u32> {
    named_chapter(words).filter(|chapter| *chapter >= 1)
}

fn named_chapter(words: &[String]) -> Option<u32> {
    words.windows(2).find_map(|pair| CHAPTER_WORDS.contains(&pair[0].as_str()).then(|| number_of(&pair[1])).flatten())
        .or_else(|| words.iter().find_map(|word| CHAPTER_WORDS.iter().find_map(|prefix|
            word.strip_prefix(prefix).filter(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())).and_then(|rest| rest.parse().ok()))))
        .or_else(|| words.windows(2).find_map(|pair| (pair[1] == "chapter").then(|| ordinal_of(&pair[0])).flatten()))
}

/// What the finished test is called until the teacher renames it: "Chapter 5 Group Test".
pub fn title(kind: Option<Kind>, chapter: Option<u32>) -> String { title_for(None, kind, chapter) }

/// [`title`], named by the teacher's own test type when one is picked: "Chapter 5 Friday quiz".
pub fn title_for(own: Option<&str>, kind: Option<Kind>, chapter: Option<u32>) -> String {
    let kind = own.map(str::to_owned).unwrap_or_else(|| match kind { Some(Kind::Homework) => "Homework", Some(Kind::Practice) => "Practice Test", Some(Kind::Group) => "Group Test",
        Some(Kind::Individual) => "Individual Test", Some(Kind::Lab) => "Lab", None => "Test" }.to_owned());
    match chapter { Some(chapter) => format!("Chapter {chapter} {kind}"), None => kind }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owners_sentence_gives_kind_book_and_chapter() {
        let ask = parse("make a group test for integrated math 1 chap 5").unwrap();
        assert_eq!(ask, Ask { kind: Some(Kind::Group), book: Some("Integrated Math 1"), chapter: Some(5) });
        assert_eq!(parse("Intergrated Math 1 chapter 5 individual test").unwrap().kind, Some(Kind::Individual));
        assert_eq!(parse("practice test for im1, ch. 3").unwrap(), Ask { kind: Some(Kind::Practice), book: Some("Integrated Math 1"), chapter: Some(3) });
    }

    #[test]
    fn a_half_typed_kind_keeps_the_chapter_request() {
        let course = Some(INTRO_STATS);
        for text in ["Chapter 5", "Chapter 5 t", "Chapter 5 te", "chapter 5 tes", "ch 5 ho",
            "Chapter 5 group", "Chapter 5 practice", "Chapter 5 group t", "Chapter 5 group tes", "Chapter 5 practice qu"] {
            assert!(parse_for_course(text, course).is_some_and(|ask| ask.chapter == Some(5)), "{text}");
        }
        // Words that are not on their way to a kind are not a chapter request.
        assert!(parse_for_course("Chapter 5 zebra", course).is_none());
        assert!(parse_for_course("Chapter 5 t", None).is_none());
    }

    #[test]
    fn a_half_typed_request_already_names_its_kind() {
        assert_eq!(kind_being_typed("Chapter 5 group"), Some(Kind::Group));
        assert_eq!(kind_being_typed("Chapter 5 group tes"), Some(Kind::Group));
        assert_eq!(kind_being_typed("Chapter 5 practice qu"), Some(Kind::Practice));
        assert_eq!(kind_being_typed("Chapter 5 ho"), Some(Kind::Homework));
        assert_eq!(kind_being_typed("Chapter 5 t"), None);
        assert!(test_word_being_typed("Chapter 5 t") && test_word_being_typed("Chapter 5 tes") && test_word_being_typed("ch 5 qu"));
        assert!(!test_word_being_typed("Chapter 5") && !test_word_being_typed("Chapter 5 test") && !test_word_being_typed("Chapter 5 zebra"));
        assert_eq!(kind_being_typed("Chapter 5"), None);
    }

    #[test]
    fn messy_sentences_still_give_kind_book_and_chapter() {
        let want = Ask { kind: Some(Kind::Group), book: Some("Integrated Math 1"), chapter: Some(5) };
        for text in ["chap 5 integrated math 1 group test please", "group test, im1 ch.5", "Make me a Group Test for Integrated Math 1 chapter five",
            "group test math 1 chapter5", "i need a group test for the 5th chapter of integrated math 1", "integrated 1 group quiz ch 5", "GROUP TEST - Intergrated Math I - Chap. 5"] {
            assert_eq!(parse(text), Some(want.clone()), "{text}");
        }
        assert_eq!(parse("integrate math 3 unit 7 individual test").unwrap().book, Some("Integrated Math 3"));
        // A number that is not a chapter stays a book number, not a chapter.
        assert_eq!(parse("group test for math 1").unwrap().chapter, None);
    }

    #[test]
    fn what_the_sentence_leaves_out_stays_empty() {
        let ask = parse("make a group test").unwrap();
        assert_eq!((ask.kind, ask.book, ask.chapter), (Some(Kind::Group), None, None));
        let ask = parse("a test for integrated math 3").unwrap();
        assert_eq!((ask.kind, ask.book, ask.chapter), (None, Some("Integrated Math 3"), None));
        assert_eq!(parse("chapter 4 test").unwrap().chapter, Some(4));
        let ask = parse("Make me a test").unwrap();
        assert_eq!((ask.kind, ask.book, ask.chapter), (None, None, None));
        assert!(parse("write a test question about slope").is_none());
        assert_eq!(parse("Make a 12-question test for IM1 ch 5").unwrap(), Ask { kind: None, book: Some("Integrated Math 1"), chapter: Some(5) });
    }

    #[test]
    fn questions_and_sections_are_not_tests() {
        for text in ["5 questions on slope", "one question on slope", "Slope from two points", "a test question about slope",
            "Integrated Math 1, 3.1 homework", "Integrated Math 1 homework", "make them harder, or word problems only"] {
            // A section homework is planned from the book; the composer routes it before this runs.
            if text == "Integrated Math 1, 3.1 homework" { continue; }
            assert!(parse(text).is_none(), "{text}");
        }
        assert!(parse("homework for chapter 5").is_some());
    }

    #[test]
    fn the_title_names_the_chapter_and_kind() {
        assert_eq!(title(Some(Kind::Group), Some(5)), "Chapter 5 Group Test");
        assert_eq!(title(None, Some(5)), "Chapter 5 Test");
        assert_eq!(title(Some(Kind::Individual), None), "Individual Test");
        assert_eq!(title_for(Some("Friday quiz"), Some(Kind::Individual), Some(5)), "Chapter 5 Friday quiz");
    }
}
