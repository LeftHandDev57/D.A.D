//! A teacher's own kinds of test: "Friday quiz — 8 questions, 6 saved, 2 points each, Period 3".
//! Each remembers the presets a teacher keeps retyping, and joins the Test list beside Group test
//! and Individual test. They are kept on this computer (`mom/test-types.json`), and follow the teacher to their other
//! computers through their D.A.D account (`share::presets_sync`).

use super::testrequest::Kind;
use serde::{Deserialize, Serialize};

pub const FILE: &str = "mom/test-types.json";

/// The most questions a test holds (the same cap as the composer's "How many").
pub const MAX_QUESTIONS: usize = 20;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TestType {
    pub name: String,
    pub kind: Option<Kind>,
    /// The book's registry title, so a renamed list entry never loses it.
    pub book: Option<String>,
    pub count: usize,
    /// How many of `count` come from questions already saved.
    pub saved: usize,
    pub points_each: Option<f32>,
    /// When set, the whole test is worth this and each question gets an equal share.
    pub total_points: Option<f32>,
    /// The class it goes into: MyOpenMath's id and the name the teacher knows it by.
    pub class: Option<(u64, String)>,
}

/// What a test is worth, worked out from whichever of the two the teacher set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Points { pub each: f32, pub total: f32 }

impl TestType {
    /// The total wins when both are set, since a total is the number the gradebook cares about.
    pub fn points(&self, count: usize) -> Option<Points> {
        let n = count.max(1) as f32;
        match (self.total_points, self.points_each) {
            (Some(total), _) if total > 0.0 => Some(Points { each: total / n, total }),
            (_, Some(each)) if each > 0.0 => Some(Points { each, total: each * n }),
            _ => None,
        }
    }

    /// The type with its numbers made sane: at least one question, no more saved than asked for.
    pub fn tidy(mut self) -> Self {
        self.name = self.name.trim().to_owned();
        self.count = self.count.clamp(1, MAX_QUESTIONS);
        self.saved = self.saved.min(self.count);
        self
    }
}

/// "6 points" or "2.5 points", never "6.0 points".
pub fn points_text(points: f32) -> String {
    let rounded = (points * 100.0).round() / 100.0;
    let number = if rounded.fract() == 0.0 { format!("{rounded:.0}") } else { format!("{rounded}") };
    format!("{number} point{}", if (rounded - 1.0).abs() < f32::EPSILON { "" } else { "s" })
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TestTypes {
    /// When the list last changed, in unix milliseconds (0: never saved here). The newest copy wins when the list is
    /// synced to the teacher's D.A.D account (`share::presets_sync`).
    pub updated_at: u64,
    pub types: Vec<TestType>,
}

impl TestTypes {
    pub fn load() -> Self { crate::store::load_json(FILE).unwrap_or_default() }

    pub fn save(&self) -> Result<(), String> { crate::store::save_json(FILE, self) }

    pub fn find(&self, name: &str) -> Option<&TestType> {
        self.types.iter().find(|t| t.name.eq_ignore_ascii_case(name.trim()))
    }

    /// Adds a type, or replaces the one with the same name. A name is needed.
    pub fn put(&mut self, ty: TestType) -> Result<(), String> {
        let ty = ty.tidy();
        if ty.name.is_empty() { return Err("Give the test type a name first.".into()); }
        if Kind::ALL.iter().any(|kind| kind.label().eq_ignore_ascii_case(&ty.name)) {
            return Err(format!("“{}” is already a kind of test. Pick another name.", ty.name));
        }
        match self.types.iter_mut().find(|t| t.name.eq_ignore_ascii_case(&ty.name)) {
            Some(old) => *old = ty,
            None => self.types.push(ty),
        }
        self.touch();
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.types.len();
        self.types.retain(|t| !t.name.eq_ignore_ascii_case(name.trim()));
        let removed = self.types.len() != before;
        if removed { self.touch(); }
        removed
    }

    /// Stamps a change, always later than the stamp before it.
    fn touch(&mut self) { self.updated_at = crate::share::presets_sync::next_stamp(self.updated_at); }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiz() -> TestType {
        TestType { name: "Friday quiz".into(), kind: Some(Kind::Individual), book: Some("Integrated Math 1".into()),
            count: 8, saved: 6, points_each: Some(2.0), total_points: None, class: Some((7, "Period 3".into())) }
    }

    #[test]
    fn points_come_from_each_or_from_the_total() {
        let mut ty = quiz();
        assert_eq!(ty.points(8), Some(Points { each: 2.0, total: 16.0 }));
        ty.total_points = Some(20.0);
        assert_eq!(ty.points(8), Some(Points { each: 2.5, total: 20.0 }), "the total wins");
        ty.points_each = None;
        ty.total_points = None;
        assert_eq!(ty.points(8), None);
    }

    #[test]
    fn points_read_plainly() {
        assert_eq!(points_text(1.0), "1 point");
        assert_eq!(points_text(2.0), "2 points");
        assert_eq!(points_text(2.5), "2.5 points");
        assert_eq!(points_text(100.0 / 3.0), "33.33 points");
    }

    #[test]
    fn a_type_is_saved_by_name_and_replaced_by_the_same_name() {
        let mut all = TestTypes::default();
        all.put(quiz()).unwrap();
        let mut again = quiz();
        again.name = "  friday QUIZ ".into();
        again.count = 5;
        all.put(again).unwrap();
        assert_eq!(all.types.len(), 1);
        assert_eq!(all.find("Friday quiz").unwrap().count, 5);
        assert!(all.remove("FRIDAY QUIZ"));
        assert!(!all.remove("Friday quiz"));
    }

    #[test]
    fn a_name_is_needed_and_cannot_hide_a_built_in_kind() {
        let mut all = TestTypes::default();
        let mut nameless = quiz();
        nameless.name = "  ".into();
        assert!(all.put(nameless).is_err());
        let mut taken = quiz();
        taken.name = "group test".into();
        assert!(all.put(taken).is_err());
        assert!(all.types.is_empty());
    }

    #[test]
    fn the_numbers_are_made_sane_and_survive_a_round_trip() {
        let mut ty = quiz();
        ty.count = 99;
        ty.saved = 50;
        let ty = ty.tidy();
        assert_eq!((ty.count, ty.saved), (MAX_QUESTIONS, MAX_QUESTIONS));
        let all = TestTypes { types: vec![quiz()], ..Default::default() };
        let text = serde_json::to_string(&all).unwrap();
        assert_eq!(serde_json::from_str::<TestTypes>(&text).unwrap(), all);
        assert_eq!(serde_json::from_str::<TestTypes>("{}").unwrap(), TestTypes::default());
    }

    #[test]
    fn every_change_is_stamped_later_than_the_last_and_a_failed_one_is_not() {
        let mut all = TestTypes::default();
        assert_eq!(all.updated_at, 0);
        all.put(quiz()).unwrap();
        let first = all.updated_at;
        assert!(first > 0);
        // a list from a computer whose clock runs far ahead: the next edit here is still the newer
        all.updated_at = first + 10_000_000;
        let ahead = all.updated_at;
        all.put(TestType { count: 3, ..quiz() }).unwrap();
        assert!(all.updated_at > ahead);
        let before = all.updated_at;
        assert!(!all.remove("no such type"));
        assert!(all.put(TestType { name: " ".into(), ..quiz() }).is_err());
        assert_eq!(all.updated_at, before, "nothing changed, so nothing is stamped");
        assert!(all.remove("friday quiz"));
        assert!(all.updated_at > before);
    }

    #[test]
    fn a_list_saved_before_stamps_existed_reads_as_never_stamped() {
        let old: TestTypes = serde_json::from_str(r#"{"types":[{"name":"Friday quiz","count":4}]}"#).unwrap();
        assert_eq!((old.updated_at, old.types.len()), (0, 1));
    }
}
