//! A teacher's own labels for their questions ("Warm-ups", "Retake pool"): names they invent, put on
//! a question, and filter the Library by. Kept on this computer (`mom/labels.json`):
//!
//! ```json
//! {"updated_at": 1733270000000, "labels": ["Warm-ups"], "assigned": {"mine:0a1…": ["Warm-ups"]}}
//! ```
//!
//! `updated_at` is unix milliseconds and moves on every change, so an account sync can tell which copy
//! is newer. A question is named by `Entry::id` in the Library (`mom::library`): `mine:<saved id>` for a
//! question of My Questions, `bank:<file in the bank>` for a bank question and `qid:<MyOpenMath id>` for
//! one copied from MyOpenMath. Those stay the same when a question's text is edited.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const FILE: &str = "mom/labels.json";

/// The longest a label's name may be, in letters.
pub const MAX_LEN: usize = 40;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Labels {
    /// Unix milliseconds of the last change.
    pub updated_at: u64,
    /// The teacher's labels, in the order they made them.
    pub labels: Vec<String>,
    /// Question id → the labels on it.
    pub assigned: BTreeMap<String, Vec<String>>,
}

fn now_millis() -> u64 {
    web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// A label's name as it is kept: trimmed, with runs of spaces made one. Says what is wrong with it.
pub fn clean(name: &str) -> Result<String, String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() { return Err("Type a name for the label first.".into()); }
    if name.chars().count() > MAX_LEN { return Err(format!("Keep a label to {MAX_LEN} letters or fewer.")); }
    Ok(name)
}

fn same(a: &str, b: &str) -> bool { a.to_lowercase() == b.to_lowercase() }

impl Labels {
    pub fn load() -> Self {
        let mut labels: Labels = crate::store::load_json(FILE).unwrap_or_default();
        labels.repair();
        labels
    }

    pub fn save(&self) -> Result<(), String> { crate::store::save_json(FILE, self) }

    /// Makes a file written elsewhere (or by hand) agree with itself: no repeated label, and every
    /// label on a question is also in the list. Does not count as a change.
    pub fn repair(&mut self) {
        let mut kept: Vec<String> = Vec::new();
        let listed = std::mem::take(&mut self.labels);
        let used: Vec<String> = self.assigned.values().flatten().cloned().collect();
        for name in listed.into_iter().chain(used) {
            let Ok(name) = clean(&name) else { continue };
            if !kept.iter().any(|have| same(have, &name)) { kept.push(name); }
        }
        let canonical = |name: &str| kept.iter().find(|have| same(have, name)).cloned();
        for names in self.assigned.values_mut() {
            let mut fixed: Vec<String> = Vec::new();
            for name in names.iter() {
                if let Some(name) = canonical(name) && !fixed.contains(&name) { fixed.push(name); }
            }
            *names = fixed;
        }
        self.assigned.retain(|id, names| !id.is_empty() && !names.is_empty());
        self.labels = kept;
    }

    fn touch(&mut self) { self.updated_at = now_millis().max(self.updated_at + 1); }

    /// The label as it is kept, whatever the case it is asked for in.
    pub fn find(&self, name: &str) -> Option<&String> { self.labels.iter().find(|have| same(have, name.trim())) }

    /// Makes a new label. Says so when there is one by that name already.
    pub fn create(&mut self, name: &str) -> Result<String, String> {
        let name = clean(name)?;
        if let Some(have) = self.find(&name) { return Err(format!("You already have a label called “{have}”.")); }
        self.labels.push(name.clone());
        self.touch();
        Ok(name)
    }

    /// Gives a label a new name, on every question that has it. Only the capital letters may change.
    pub fn rename(&mut self, old: &str, new: &str) -> Result<(), String> {
        let new = clean(new)?;
        let at = self.labels.iter().position(|have| same(have, old.trim())).ok_or("That label is not here any more.")?;
        if let Some(other) = self.labels.iter().enumerate().find(|(i, have)| *i != at && same(have, &new)).map(|(_, have)| have) {
            return Err(format!("You already have a label called “{other}”."));
        }
        let before = self.labels[at].clone();
        if before == new { return Ok(()); }
        self.labels[at] = new.clone();
        for names in self.assigned.values_mut() {
            for name in names.iter_mut().filter(|name| same(name, &before)) { *name = new.clone(); }
        }
        self.touch();
        Ok(())
    }

    /// Takes a label away, and off every question that has it. Whether there was one.
    pub fn delete(&mut self, name: &str) -> bool {
        let Some(at) = self.labels.iter().position(|have| same(have, name.trim())) else { return false };
        let gone = self.labels.remove(at);
        for names in self.assigned.values_mut() { names.retain(|have| !same(have, &gone)); }
        self.assigned.retain(|_, names| !names.is_empty());
        self.touch();
        true
    }

    /// Puts a label on a question, making the label first when it is new. Returns the label as kept.
    pub fn assign(&mut self, id: &str, name: &str) -> Result<String, String> {
        let name = clean(name)?;
        if id.is_empty() { return Err("This question cannot take a label.".into()); }
        let (name, is_new) = match self.find(&name) { Some(have) => (have.clone(), false), None => (name, true) };
        if !is_new && self.has(id, &name) { return Ok(name); }
        if is_new { self.labels.push(name.clone()); }
        self.assigned.entry(id.to_owned()).or_default().push(name.clone());
        self.touch();
        Ok(name)
    }

    /// Takes a label off a question (the label stays in the list). Whether it was on.
    pub fn unassign(&mut self, id: &str, name: &str) -> bool {
        let Some(names) = self.assigned.get_mut(id) else { return false };
        let before = names.len();
        names.retain(|have| !same(have, name.trim()));
        let changed = names.len() != before;
        if names.is_empty() { self.assigned.remove(id); }
        if changed { self.touch(); }
        changed
    }

    /// The labels on a question, in the order they were put on.
    pub fn of(&self, id: &str) -> &[String] { self.assigned.get(id).map_or(&[], Vec::as_slice) }

    pub fn has(&self, id: &str, name: &str) -> bool { self.of(id).iter().any(|have| same(have, name.trim())) }

    /// How many questions carry a label.
    pub fn count(&self, name: &str) -> usize { self.assigned.values().filter(|names| names.iter().any(|have| same(have, name.trim()))).count() }

    /// The Library's label filter: every question when none is picked, else those that carry it.
    pub fn matches(&self, id: &str, wanted: &str) -> bool { wanted.is_empty() || self.has(id, wanted) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some() -> Labels {
        let mut all = Labels::default();
        all.assign("mine:a", "Warm-ups").unwrap();
        all.assign("mine:a", "Retake pool").unwrap();
        all.assign("bank:questions/im1/x.php", "warm-ups").unwrap();
        all
    }

    #[test]
    fn a_name_is_trimmed_not_empty_and_not_too_long() {
        assert_eq!(clean("  Warm-ups   for  Monday ").unwrap(), "Warm-ups for Monday");
        assert!(clean("   ").is_err());
        assert!(clean(&"a".repeat(MAX_LEN)).is_ok());
        assert!(clean(&"a".repeat(MAX_LEN + 1)).is_err());
        assert!(clean(&"é".repeat(MAX_LEN)).is_ok(), "letters are counted, not bytes");
    }

    #[test]
    fn a_label_is_made_once_whatever_its_case() {
        let mut all = Labels::default();
        assert_eq!(all.create("  Warm-ups ").unwrap(), "Warm-ups");
        assert!(all.create("WARM-UPS").is_err());
        assert!(all.create("").is_err());
        all.create("Retake pool").unwrap();
        assert_eq!(all.labels, ["Warm-ups", "Retake pool"], "kept in the order they were made");
        assert_eq!(all.find("warm-ups").map(String::as_str), Some("Warm-ups"));
    }

    #[test]
    fn assigning_reuses_the_label_and_never_doubles_up() {
        let all = some();
        assert_eq!(all.labels, ["Warm-ups", "Retake pool"], "'warm-ups' was the same label");
        assert_eq!(all.of("bank:questions/im1/x.php"), ["Warm-ups"], "kept under the label's own spelling");
        let mut all = all;
        let stamp = all.updated_at;
        assert_eq!(all.assign("mine:a", "WARM-UPS").unwrap(), "Warm-ups");
        assert_eq!(all.of("mine:a"), ["Warm-ups", "Retake pool"]);
        assert_eq!(all.updated_at, stamp, "nothing changed, so no new stamp");
        assert!(all.assign("", "Warm-ups").is_err());
        assert!(all.assign("mine:a", "x".repeat(41).as_str()).is_err());
    }

    #[test]
    fn unassigning_leaves_the_label_in_the_list() {
        let mut all = some();
        assert!(all.unassign("mine:a", "retake POOL"));
        assert!(!all.unassign("mine:a", "Retake pool"));
        assert!(!all.unassign("mine:nope", "Warm-ups"));
        assert_eq!(all.of("mine:a"), ["Warm-ups"]);
        assert!(all.find("Retake pool").is_some());
        assert_eq!(all.count("Retake pool"), 0);
        assert!(all.unassign("mine:a", "Warm-ups"));
        assert!(!all.assigned.contains_key("mine:a"), "an empty list is not kept");
    }

    #[test]
    fn renaming_changes_it_on_every_question() {
        let mut all = some();
        all.rename("warm-ups", "Starters").unwrap();
        assert_eq!(all.labels, ["Starters", "Retake pool"]);
        assert_eq!(all.of("mine:a"), ["Starters", "Retake pool"]);
        assert_eq!(all.of("bank:questions/im1/x.php"), ["Starters"]);
        all.rename("starters", "STARTERS").unwrap();
        assert_eq!(all.labels[0], "STARTERS", "only the capitals may change");
        assert!(all.rename("Starters", "retake pool").is_err(), "another label has the name");
        assert!(all.rename("Starters", "  ").is_err());
        assert!(all.rename("Missing", "Anything").is_err());
        assert_eq!(all.labels, ["STARTERS", "Retake pool"]);
    }

    #[test]
    fn deleting_takes_the_label_off_every_question() {
        let mut all = some();
        assert!(all.delete("WARM-UPS"));
        assert!(!all.delete("Warm-ups"));
        assert_eq!(all.labels, ["Retake pool"]);
        assert_eq!(all.of("mine:a"), ["Retake pool"]);
        assert!(!all.assigned.contains_key("bank:questions/im1/x.php"));
    }

    #[test]
    fn the_filter_keeps_questions_with_the_label() {
        let all = some();
        assert!(all.matches("mine:a", ""));
        assert!(all.matches("mine:zzz", ""), "no label picked shows everything");
        assert!(all.matches("mine:a", "Retake pool"));
        assert!(!all.matches("bank:questions/im1/x.php", "Retake pool"));
        assert_eq!(all.count("Warm-ups"), 2);
    }

    #[test]
    fn every_change_moves_the_stamp_forward() {
        let mut all = Labels::default();
        let mut last = all.updated_at;
        let mut moved = |all: &Labels| { assert!(all.updated_at > last); last = all.updated_at; };
        all.create("A").unwrap(); moved(&all);
        all.assign("q", "A").unwrap(); moved(&all);
        all.assign("q", "B").unwrap(); moved(&all);
        all.rename("A", "C").unwrap(); moved(&all);
        all.unassign("q", "C"); moved(&all);
        all.delete("B"); moved(&all);
        assert!(all.updated_at > 1_600_000_000_000, "unix milliseconds");
    }

    #[test]
    fn the_file_has_the_agreed_shape_and_survives_a_round_trip() {
        let all = some();
        let value = serde_json::to_value(&all).unwrap();
        assert_eq!(value["labels"], serde_json::json!(["Warm-ups", "Retake pool"]));
        assert_eq!(value["assigned"]["mine:a"], serde_json::json!(["Warm-ups", "Retake pool"]));
        assert!(value["updated_at"].is_u64());
        let text = serde_json::to_string(&all).unwrap();
        assert_eq!(serde_json::from_str::<Labels>(&text).unwrap(), all);
    }

    #[test]
    fn an_old_or_empty_file_reads_as_no_labels() {
        assert_eq!(serde_json::from_str::<Labels>("{}").unwrap(), Labels::default());
        assert_eq!(serde_json::from_str::<Labels>(r#"{"labels":["A"]}"#).unwrap().labels, ["A"]);
        let only_time: Labels = serde_json::from_str(r#"{"updated_at": 5}"#).unwrap();
        assert_eq!((only_time.updated_at, only_time.labels.len(), only_time.assigned.len()), (5, 0, 0));
    }

    #[test]
    fn a_file_that_disagrees_with_itself_is_put_right() {
        let mut all: Labels = serde_json::from_str(
            r#"{"updated_at": 9, "labels": ["A", "a", " B "], "assigned": {"q1": ["a", "A", "C"], "q2": [], "": ["A"]}}"#).unwrap();
        all.repair();
        assert_eq!(all.labels, ["A", "B", "C"]);
        assert_eq!(all.of("q1"), ["A", "C"]);
        assert_eq!(all.assigned.len(), 1);
        assert_eq!(all.updated_at, 9, "mending is not a change");
    }
}
