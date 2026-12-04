//! The Library page: every question in the S.T.E.V.E. bank and in My Questions, filtered by book,
//! topic, type, level, where it is used and status. The loading is `mom::library`; this is the page.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Ui};

use crate::mom::labels::Labels;
use crate::mom::library::{self, Entry, Filter, Mine, Status};
use crate::{kit, pageshell, theme};

/// Where the teacher's own level for each book is kept, since the bank only says it for a few.
const LEVELS: &str = "mom/library-levels.json";
const LEVEL_CHOICES: [&str; 2] = ["High school", "College"];
const ROW_H: f32 = 54.0;

type Loaded = Result<Vec<Entry>, String>;

/// A self-test run over the unchecked questions, on its own thread.
struct CheckRun {
    total: usize,
    done: AtomicUsize,
    stop: AtomicBool,
    /// Set when the thread ends: how it ended.
    ended: Mutex<Option<Result<(), String>>>,
}

/// What the teacher did on a row, for the caller to carry out (it owns the rest of the app's state).
pub enum Act {
    /// Open a question of My Questions, by its source.
    OpenMine(String),
    /// Bring a bank question into My Questions through Import: the file name and its code.
    Import(String, String),
}

/// The teacher's own labels on this page: the file, what is typed into its boxes, what is open.
#[derive(Default)]
struct LabelState {
    /// Read when first needed, and again on each visit to the page.
    doc: Option<Labels>,
    /// The list is narrowed to questions with this label ("" for all of them).
    filter: String,
    /// The "Add label" box in a question's preview.
    input: String,
    /// The "New label" box in Manage labels.
    new: String,
    open: bool,
    /// A label being renamed: its name now, and what is typed.
    rename: Option<(String, String)>,
    /// A label waiting for "yes, delete it".
    confirm: Option<String>,
    /// What went wrong with the last change, in plain words.
    note: Option<String>,
}

impl LabelState {
    fn doc(&mut self) -> &mut Labels {
        // The account's copy replaced the file: read it again, or this copy would be saved over it.
        #[cfg(not(target_arch = "wasm32"))]
        if crate::share::presets_sync::take_pulled("labels") { self.doc = None; }
        self.doc.get_or_insert_with(Labels::load)
    }

    /// Makes a change and keeps it on disk. A change that cannot be made says why, in `note`.
    fn change<R>(&mut self, make: impl FnOnce(&mut Labels) -> Result<R, String>) -> Option<R> {
        self.note = None;
        match make(self.doc()) {
            Ok(done) => {
                if let Err(error) = self.doc().save() { self.note = Some(format!("Your labels could not be saved: {error}")); }
                Some(done)
            }
            Err(error) => { self.note = Some(error); None }
        }
    }

    fn names(&mut self) -> Vec<String> { self.doc().labels.clone() }
}

#[derive(Default)]
pub struct Page {
    entries: Option<Loaded>,
    loading: Option<Arc<Mutex<Option<Loaded>>>>,
    pub filter: Filter,
    /// The question being previewed, by index into the entries.
    preview: Option<usize>,
    /// The teacher's level for a book, over what the bank says.
    levels: Option<HashMap<String, String>>,
    levels_open: bool,
    bank_note: Option<String>,
    engine: String,
    check: Option<Arc<CheckRun>>,
    check_note: Option<Result<String, String>>,
    copy: Option<Arc<CheckRun>>,
    copy_note: Option<Result<String, String>>,
    lab: LabelState,
}

impl Page {
    /// Leaving the page frees the questions; the filter stays for the next visit.
    pub fn leave(&mut self) {
        for run in [&self.check, &self.copy].into_iter().flatten() { run.stop.store(true, Ordering::Relaxed); }
        self.check = None;
        self.copy = None;
        self.entries = None;
        self.loading = None;
        self.preview = None;
        self.lab.doc = None;
    }

    fn start(&mut self, ctx: &egui::Context, index: Option<std::path::PathBuf>, mine: Vec<Mine>) {
        let slot = Arc::new(Mutex::new(None));
        self.loading = Some(slot.clone());
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let loaded = library::load(index.as_deref(), mine, &library::load_checks(), &library::load_fetched());
            if let Ok(mut slot) = slot.lock() { *slot = Some(loaded); }
            ctx.request_repaint();
        });
    }

    fn start_check(&mut self, ctx: &egui::Context, items: Vec<(String, String)>) {
        let run = Arc::new(CheckRun { total: items.len(), done: AtomicUsize::new(0), stop: AtomicBool::new(false), ended: Mutex::new(None) });
        self.check = Some(run.clone());
        self.check_note = None;
        let (ctx, engine) = (ctx.clone(), self.engine.clone());
        std::thread::spawn(move || {
            let mut checks = library::load_checks();
            let result = library::run_checks(items, &engine, &run.done, &|| run.stop.load(Ordering::Relaxed), &mut checks);
            if let Ok(mut ended) = run.ended.lock() { *ended = Some(result); }
            ctx.request_repaint();
        });
    }

    fn start_copy(&mut self, ctx: &egui::Context, items: Vec<(String, String)>) {
        let run = Arc::new(CheckRun { total: items.len(), done: AtomicUsize::new(0), stop: AtomicBool::new(false), ended: Mutex::new(None) });
        self.copy = Some(run.clone());
        self.copy_note = None;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = copy_run(&ctx, items, &run);
            if let Ok(mut ended) = run.ended.lock() { *ended = Some(result); }
            ctx.request_repaint();
        });
    }

    fn collect_copy(&mut self) {
        let Some(run) = self.copy.clone() else { return };
        let ended = run.ended.lock().ok().and_then(|mut ended| ended.take());
        if let Some(result) = ended {
            let done = run.done.load(Ordering::Relaxed);
            self.copy_note = Some(result.map(|()| format!("Copied {done} of {} questions from MyOpenMath.", run.total)));
            self.copy = None;
            self.entries = None;
        }
    }

    /// A finished run ends the page's old list, so the new results show.
    fn collect_check(&mut self) {
        let Some(run) = self.check.clone() else { return };
        let ended = run.ended.lock().ok().and_then(|mut ended| ended.take());
        if let Some(result) = ended {
            let done = run.done.load(Ordering::Relaxed);
            self.check_note = Some(result.map(|()| format!("Checked {done} of {} questions.", run.total)));
            self.check = None;
            self.entries = None;
        }
    }

    fn collect(&mut self) {
        let done = self.loading.as_ref().and_then(|slot| slot.lock().ok().and_then(|mut slot| slot.take()));
        if let Some(done) = done {
            self.loading = None;
            self.entries = Some(done);
        }
    }

    fn level_of(&self, entry: &Entry) -> Vec<String> {
        let mut levels = entry.levels.clone();
        if let Some(chosen) = &self.levels {
            for book in &entry.books {
                if let Some(level) = chosen.get(book) && !levels.contains(level) { levels.push(level.clone()); }
            }
        }
        levels
    }

    fn matches(&self, entry: &Entry) -> bool {
        let mut plain = self.filter.clone();
        plain.level.clear();
        plain.matches(entry) && (self.filter.level.is_empty() || self.level_of(entry).contains(&self.filter.level))
            && self.lab.doc.as_ref().is_none_or(|labels| labels.matches(&entry.id, &self.lab.filter))
    }
}

fn filter_box(ui: &mut Ui, label: &str, value: &mut String, options: &[&str]) {
    egui::ComboBox::from_id_salt(label).selected_text(if value.is_empty() { label } else { value.as_str() })
        .width(150.0)
        .show_ui(ui, |ui| {
            ui.selectable_value(value, String::new(), label);
            for option in options { ui.selectable_value(value, (*option).to_owned(), *option); }
        });
}

fn file_name(entry: &Entry) -> String {
    if let Some(qid) = &entry.qid { return format!("myopenmath-{qid}.php"); }
    let stem = entry.path.as_ref().and_then(|path| path.file_stem()).and_then(|name| name.to_str()).unwrap_or("question");
    format!("{stem}.php")
}

fn status_color(status: Status) -> egui::Color32 {
    match status {
        Status::Ready => theme::accent_col(),
        Status::NeedsCheck | Status::NotAutoGraded | Status::InMyOpenMath => theme::muted_col(),
        Status::Broken => theme::red(),
    }
}

/// Draws the page. `index` is the bank's question index, `mine` the teacher's own questions as they
/// are now. Returns what to do, if a button was pressed.
pub fn show(ui: &mut Ui, page: &mut Page, index: Option<std::path::PathBuf>, engine: &str, mine: impl FnOnce() -> Vec<Mine>) -> Option<Act> {
    page.engine = engine.to_owned();
    page.collect_check();
    page.collect_copy();
    pageshell::title(ui, "", "Question Library",
        "Every question in your bank and in My Questions. Filter by book, topic, type, level, where it is used or whether it is ready. Put your own labels on questions to group them your way.");
    ui.add_space(12.0);
    ui.horizontal_wrapped(|ui| {
        match &index {
            Some(path) => {
                let path = path.canonicalize().unwrap_or_else(|_| path.clone());
                let place = path.parent().and_then(std::path::Path::parent).unwrap_or(&path);
                ui.label(theme::muted(format!("Question bank: {}", place.display())).size(12.5));
            }
            None => { ui.label(theme::muted("No question bank found, so only My Questions is here.").size(12.5)); }
        }
        if kit::link(ui, "Choose question bank", false).clicked() && let Some(folder) = crate::platform::pick_folder() {
            match crate::mom::ebook::choose_bank(&folder) {
                Ok(_) => { page.bank_note = None; page.leave(); }
                Err(error) => page.bank_note = Some(error),
            }
        }
    });
    if let Some(note) = &page.bank_note { ui.colored_label(theme::red(), note); }
    ui.add_space(8.0);
    if page.levels.is_none() { page.levels = Some(crate::store::load_json(LEVELS).unwrap_or_default()); }
    page.collect();
    if page.entries.is_none() && page.loading.is_none() { page.start(ui.ctx(), index.clone(), mine()); }
    let mut act = None;
    let mut save_levels = false;
    pageshell::card(ui, |ui| {
        // Taken out while drawn, so the rows can change the page's filter and preview.
        let taken = page.entries.take();
        match &taken {
            Some(Ok(entries)) => save_levels = body(ui, page, entries),
            Some(Err(error)) => { ui.colored_label(theme::red(), error); }
            None => {
                ui.horizontal(|ui| { ui.spinner(); ui.label(theme::muted("Reading the bank…")); });
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
        page.entries = taken;
    });
    if save_levels && let Some(levels) = &page.levels { let _ = crate::store::save_json(LEVELS, levels); }
    if let Some(shown) = page.preview && let Some(Ok(entries)) = &page.entries && let Some(entry) = entries.get(shown) {
        let (close, picked) = preview(ui.ctx(), entry, &mut page.lab);
        if let Some(picked) = picked { act = Some(picked); }
        if close || act.is_some() { page.preview = None; }
    }
    act
}

/// The filters, the count and the rows. Returns whether a book's level changed.
fn body(ui: &mut Ui, page: &mut Page, entries: &[Entry]) -> bool {
    let mut save_levels = false;
    ui.add(egui::TextEdit::singleline(&mut page.filter.query).hint_text("Search by title, section, topic or book").desired_width(f32::INFINITY));
    let mut filter = page.filter.clone();
    ui.horizontal_wrapped(|ui| {
        filter_box(ui, "All books", &mut filter.book, &library::options(entries, |e| e.books.iter().map(String::as_str).collect()));
        filter_box(ui, "All topics", &mut filter.topic, &library::options(entries, |e| vec![e.topic.as_str()]));
        filter_box(ui, "All types", &mut filter.kind, &library::options(entries, |e| vec![e.kind.as_str()]));
        filter_box(ui, "All levels", &mut filter.level, &LEVEL_CHOICES);
        filter_box(ui, "Used in anything", &mut filter.used, &library::options(entries, |e| e.used_in.iter().map(String::as_str).collect()));
        filter_box(ui, "Any status", &mut filter.status, &["Ready", "Needs check", "Broken", "Not auto-graded", "In MyOpenMath only"]);
    });
    page.filter = filter;
    label_bar(ui, &mut page.lab);
    let matches: Vec<usize> = entries.iter().enumerate().filter(|(_, entry)| page.matches(entry)).map(|(i, _)| i).collect();
    ui.horizontal(|ui| {
        ui.label(theme::muted(format!("{} of {} questions", matches.len(), entries.len())));
        if (page.filter != Filter::default() || !page.lab.filter.is_empty()) && kit::link(ui, "Clear filters", false).clicked() {
            page.filter = Filter::default();
            page.lab.filter.clear();
        }
    });
    copy_bar(ui, page, entries);
    check_bar(ui, page, entries);
    let open = page.levels_open;
    if kit::link(ui, if open { "Hide book levels" } else { "Set each book's level" }, false).clicked() { page.levels_open = !open; }
    if page.levels_open {
        ui.add(egui::Label::new(theme::muted("The bank only says a level for a few books. Say yours, and the Level filter uses it.").size(12.5)).wrap());
        let books = library::options(entries, |e| e.books.iter().map(String::as_str).collect());
        let levels = page.levels.get_or_insert_with(HashMap::new);
        for book in books {
            ui.horizontal(|ui| {
                ui.label(book);
                let before = levels.get(book).cloned().unwrap_or_default();
                let mut chosen = before.clone();
                filter_box(ui, "Not set", &mut chosen, &LEVEL_CHOICES);
                if chosen != before {
                    if chosen.is_empty() { levels.remove(book); } else { levels.insert(book.to_owned(), chosen); }
                    save_levels = true;
                }
            });
        }
    }
    ui.separator();
    if matches.is_empty() {
        ui.add_space(6.0);
        ui.label("Nothing matches. Try a different search or clear a filter.");
        return save_levels;
    }
    let height = (ui.available_height() - 8.0).max(ROW_H * 3.0);
    egui::ScrollArea::vertical().id_salt("library_rows").max_height(height).auto_shrink([false, false])
        .show_rows(ui, ROW_H, matches.len(), |ui, range| {
            for at in range {
                let index = matches[at];
                ui.push_id(index, |ui| row(ui, page, &entries[index], index));
            }
        });
    save_levels
}

/// On the worker: a signed-in MyOpenMath tab (D.A.D's own browser for adding questions, using the
/// saved login if there is one), then the copy.
fn copy_run(ctx: &egui::Context, items: Vec<(String, String)>, run: &CheckRun) -> Result<(), String> {
    use crate::mom::{desktop_browser, poster};
    let mut tab = desktop_browser::tab(desktop_browser::Surface::Transfer, f64::from(ctx.pixels_per_point()))?;
    let mut ready = poster::signed_in(&mut tab)?;
    if !ready && let Some((user, password)) = poster::saved_login() {
        ready = poster::sign_in_with(&mut tab, &user, &password)?;
    }
    if !ready {
        return Err("D.A.D isn't signed in to MyOpenMath. Add any question to MyOpenMath once and sign in in its browser, then copy again.".into());
    }
    let mut file = library::load_fetched();
    library::copy_from_myopenmath(&mut tab, items, &run.done, &|| run.stop.load(Ordering::Relaxed), &mut file)
}

/// The copy of questions an assignment names that are not in the bank: a button, then its progress.
fn copy_bar(ui: &mut Ui, page: &mut Page, entries: &[Entry]) {
    if let Some(run) = &page.copy {
        let done = run.done.load(Ordering::Relaxed);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(theme::muted(format!("Copying {done} of {} questions from MyOpenMath…", run.total)));
            if kit::link(ui, "Stop", false).clicked() { run.stop.store(true, Ordering::Relaxed); }
        });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        return;
    }
    match &page.copy_note {
        Some(Ok(note)) => { ui.label(theme::muted(note.as_str()).size(12.5)); }
        Some(Err(error)) => { ui.colored_label(theme::red(), error); }
        None => {}
    }
    let waiting = library::to_copy(entries);
    if !waiting.is_empty() {
        ui.horizontal_wrapped(|ui| {
            if kit::secondary(ui, &format!("Copy {} from MyOpenMath", waiting.len()), 32.0).clicked() {
                page.start_copy(ui.ctx(), waiting.clone());
            }
            ui.label(theme::muted("Reads each question's code, so you can preview, check and reuse it. Nothing in MyOpenMath changes.").size(12.5));
        });
    }
}

/// The self-test of the questions never checked: a button, then its progress.
fn check_bar(ui: &mut Ui, page: &mut Page, entries: &[Entry]) {
    if let Some(run) = &page.check {
        let done = run.done.load(Ordering::Relaxed);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(theme::muted(format!("Checking {done} of {} questions…", run.total)));
            if kit::link(ui, "Stop", false).clicked() { run.stop.store(true, Ordering::Relaxed); }
        });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        return;
    }
    match &page.check_note {
        Some(Ok(note)) => { ui.label(theme::muted(note.as_str()).size(12.5)); }
        Some(Err(error)) => { ui.colored_label(theme::red(), format!("The check stopped: {error}")); }
        None => {}
    }
    let waiting = library::unchecked(entries);
    if !waiting.is_empty() {
        ui.horizontal_wrapped(|ui| {
            if kit::secondary(ui, &format!("Check {} questions", waiting.len()), 32.0).clicked() {
                let items = waiting.iter().map(|entry| (entry.key.clone(), entry.source.clone())).collect();
                page.start_check(ui.ctx(), items);
            }
            ui.label(theme::muted("Runs each one's self-test here, so they show as Ready or Broken.").size(12.5));
        });
    }
}

fn row(ui: &mut Ui, page: &mut Page, entry: &Entry, index: usize) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), egui::Sense::click());
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(egui::vec2(4.0, 4.0))).layout(egui::Layout::top_down(egui::Align::Min)));
    inner.set_clip_rect(rect.intersect(ui.clip_rect()));
    inner.spacing_mut().item_spacing.y = 1.0;
    inner.add(egui::Label::new(theme::strong(&entry.title)).truncate());
    inner.horizontal(|ui| {
        ui.label(egui::RichText::new(entry.status.label()).size(12.5).color(status_color(entry.status)));
        if let Some(labels) = &page.lab.doc {
            let names = labels.of(&entry.id);
            for name in names.iter().take(3) { kit::pill_no_wrap(ui, &short(name, 18), theme::accent_faded(), theme::accent_col()); }
            if names.len() > 3 { ui.label(theme::muted(format!("+{}", names.len() - 3)).size(12.5)); }
        }
        let mut parts: Vec<String> = vec![entry.topic.clone(), entry.kind.clone()];
        // A book the topic already names ("Integrated Math 1, chapter 1") is not said twice.
        parts.extend(entry.books.iter().filter(|book| !entry.topic.starts_with(book.as_str())).take(2).cloned());
        let levels = page.level_of(entry);
        parts.extend(levels);
        parts.extend(entry.used_in.iter().cloned());
        ui.add(egui::Label::new(theme::muted(parts.join(" · ")).size(12.5)).truncate());
    });
    if response.clicked() { page.preview = Some(index); }
    ui.painter().hline(rect.x_range(), rect.bottom(), egui::Stroke::new(1.0, theme::border()));
    response.on_hover_cursor(egui::CursorIcon::PointingHand);
}

/// The question's text and what it can be used for. Returns (closed, action).
fn preview(ctx: &egui::Context, entry: &Entry, lab: &mut LabelState) -> (bool, Option<Act>) {
    let mut act = None;
    let dialog = egui::Modal::new(egui::Id::new("library_preview")).show(ctx, |ui| {
        ui.set_width(520.0_f32.min(ctx.content_rect().width() - 80.0));
        pageshell::heading(ui, &entry.title);
        let mut facts = vec![entry.status.label().to_owned(), entry.kind.clone(), entry.topic.clone()];
        if !entry.section.is_empty() { facts.push(entry.section.clone()); }
        ui.add(egui::Label::new(theme::muted(facts.join(" · "))).wrap());
        if !entry.books.is_empty() {
            let used = match entry.assignments { 0 => String::new(), 1 => ", in 1 assignment".into(), n => format!(", in {n} assignments") };
            ui.add(egui::Label::new(theme::muted(format!("{}{used}", entry.books.join(", ")))).wrap());
        }
        if let Some(problem) = &entry.problem {
            ui.add(egui::Label::new(egui::RichText::new(format!("Its check found: {problem}")).size(12.5).color(theme::red())).wrap());
        }
        if let Some(warning) = &entry.warning {
            ui.add(egui::Label::new(egui::RichText::new(warning.as_str()).size(12.5).color(theme::red())).wrap());
        }
        ui.add_space(6.0);
        let text = crate::mom::MomQuestion::parse(&entry.source).qtext;
        let text = if entry.source.is_empty() { "Its code is in MyOpenMath and has not been copied here yet.".to_owned() } else { text };
        let shown: String = text.chars().take(1800).collect();
        egui::ScrollArea::vertical().max_height((ctx.content_rect().height() - 260.0).clamp(80.0, 300.0)).show(ui, |ui| {
            ui.add(egui::Label::new(egui::RichText::new(shown).monospace().size(12.5)).wrap());
        });
        label_editor(ui, entry, lab);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if entry.mine {
                if pageshell::primary(ui, "Open in My Questions").clicked() { act = Some(Act::OpenMine(entry.source.clone())); }
            } else if entry.source.is_empty() {
                if let Some(qid) = &entry.qid && pageshell::primary(ui, "Open in MyOpenMath").clicked() {
                    let cid = entry.cid.as_deref().map(|cid| format!("&cid={cid}")).unwrap_or_default();
                    ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://www.myopenmath.com/course/moddataset.php?id={qid}{cid}")));
                }
            } else if pageshell::primary(ui, "Import into My Questions").clicked() {
                act = Some(Act::Import(file_name(entry), entry.source.clone()));
            }
            ui.button("Close").clicked()
        }).inner
    });
    (dialog.inner || dialog.should_close(), act)
}

/// A name cut short for a small space, with an ellipsis where it was cut.
fn short(name: &str, most: usize) -> String {
    if name.chars().count() <= most { return name.to_owned(); }
    format!("{}…", name.chars().take(most - 1).collect::<String>().trim_end())
}

/// A label on a question: its name and a cross that takes it off. Returns whether it was pressed.
fn removable_chip(ui: &mut Ui, name: &str) -> bool {
    let col = theme::accent_col();
    ui.add(egui::Button::new(egui::RichText::new(format!("{}  ×", short(name, 28))).family(theme::bold_family()).size(12.0).color(col))
        .fill(theme::accent_faded()).stroke(egui::Stroke::new(1.0, col)).corner_radius(egui::CornerRadius::same(255)).min_size(egui::vec2(0.0, 26.0)))
        .on_hover_text(format!("Take “{name}” off this question")).clicked()
}

/// A line of what went wrong, if anything did.
fn label_note(ui: &mut Ui, lab: &LabelState) {
    if let Some(note) = &lab.note { ui.add(egui::Label::new(egui::RichText::new(note.as_str()).size(12.5).color(theme::red())).wrap()); }
}

/// The row of the teacher's labels above the list: press one to see only its questions, press it
/// again to see all. "Manage labels" opens the way to rename or delete them.
fn label_bar(ui: &mut Ui, lab: &mut LabelState) {
    let names = lab.names();
    ui.horizontal_wrapped(|ui| {
        ui.label(theme::muted("Your labels").size(12.5));
        if names.is_empty() { ui.label(theme::muted("None yet. Open a question to give it one.").size(12.5)); }
        for name in &names {
            let on = lab.filter.to_lowercase() == name.to_lowercase();
            let count = lab.doc().count(name);
            if kit::chip_toggle(ui, &format!("{} ({count})", short(name, 28)), on).on_hover_text(if on { "Show all questions again" } else { "Show only questions with this label" }).clicked() {
                lab.filter = if on { String::new() } else { name.clone() };
            }
        }
        if kit::link(ui, if lab.open { "Done managing labels" } else { "Manage labels" }, false).clicked() {
            lab.open = !lab.open;
            lab.note = None;
            lab.rename = None;
            lab.confirm = None;
        }
    });
    if lab.open { manage_labels(ui, lab, &names); }
}

/// Make, rename and delete labels. Renaming changes it on every question that has it.
fn manage_labels(ui: &mut Ui, lab: &mut LabelState, names: &[String]) {
    ui.add(egui::Label::new(theme::muted("A label is your own group, like “Warm-ups” or “Retake pool”. Rename one and every question keeps it. Delete one and it comes off every question, which stay in the Library.").size(12.5)).wrap());
    for name in names {
        let count = lab.doc().count(name);
        ui.horizontal(|ui| {
            if lab.rename.as_ref().is_some_and(|(old, _)| old == name) {
                let typed = lab.rename.as_mut().map(|(_, typed)| typed).expect("checked above");
                let field = ui.add(egui::TextEdit::singleline(typed).desired_width(200.0));
                field.request_focus();
                let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
                let escape = ui.input(|input| input.key_pressed(egui::Key::Escape));
                let save = kit::secondary(ui, "Save", 28.0).clicked() || enter;
                let cancel = kit::link(ui, "Cancel", false).clicked() || escape;
                if save && let Some((old, typed)) = lab.rename.clone() {
                    if lab.change(|labels| labels.rename(&old, &typed)).is_some() {
                        if lab.filter.to_lowercase() == old.to_lowercase() { lab.filter = crate::mom::labels::clean(&typed).unwrap_or_default(); }
                        lab.rename = None;
                    }
                } else if cancel {
                    lab.rename = None;
                    lab.note = None;
                }
            } else {
                ui.label(theme::strong(short(name, 40)));
                ui.label(theme::muted(match count { 0 => "no questions".to_owned(), 1 => "1 question".to_owned(), n => format!("{n} questions") }).size(12.5));
                if kit::link(ui, "Rename", false).clicked() { lab.rename = Some((name.clone(), name.clone())); lab.confirm = None; lab.note = None; }
                if lab.confirm.as_ref() != Some(name) && kit::danger_text_button(ui, "Delete").clicked() { lab.confirm = Some(name.clone()); lab.rename = None; lab.note = None; }
            }
        });
        if lab.confirm.as_ref() == Some(name) {
            ui.horizontal_wrapped(|ui| {
                let from = match count { 0 => String::new(), 1 => " It comes off 1 question.".into(), n => format!(" It comes off {n} questions.") };
                ui.label(theme::muted(format!("Delete “{}”?{from}", short(name, 40))).size(12.5));
                if kit::danger_text_button(ui, "Yes, delete it").clicked() {
                    if lab.change(|labels| Ok(labels.delete(name))).is_some() && lab.filter.to_lowercase() == name.to_lowercase() { lab.filter.clear(); }
                    lab.confirm = None;
                }
                if kit::link(ui, "Keep it", false).clicked() { lab.confirm = None; }
            });
        }
    }
    ui.horizontal(|ui| {
        let field = ui.add(egui::TextEdit::singleline(&mut lab.new).hint_text("New label, like Warm-ups").desired_width(200.0));
        let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        if (kit::secondary(ui, "Add label", 28.0).clicked() || enter) && !lab.new.trim().is_empty() {
            let typed = std::mem::take(&mut lab.new);
            if lab.change(|labels| labels.create(&typed)).is_none() { lab.new = typed; }
        }
    });
    label_note(ui, lab);
    ui.separator();
}

/// A question's own labels, in its preview: each with a cross, a box to add one, and your other
/// labels to pick from. Typing a new name and pressing Enter makes the label and puts it on.
fn label_editor(ui: &mut Ui, entry: &Entry, lab: &mut LabelState) {
    ui.add_space(8.0);
    ui.label(theme::muted("Labels").size(12.5));
    if entry.id.is_empty() {
        ui.add(egui::Label::new(theme::muted("This question cannot take a label yet.").size(12.5)).wrap());
        return;
    }
    let on: Vec<String> = lab.doc().of(&entry.id).to_vec();
    ui.horizontal_wrapped(|ui| {
        if on.is_empty() { ui.label(theme::muted("None yet. Add one below, like “Warm-ups”.").size(12.5)); }
        for name in &on {
            if removable_chip(ui, name) { lab.change(|labels| Ok(labels.unassign(&entry.id, name))); }
        }
    });
    let mut add: Option<String> = None;
    ui.horizontal(|ui| {
        let field = ui.add(egui::TextEdit::singleline(&mut lab.input).hint_text("Add label").desired_width(200.0));
        let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        if (kit::secondary(ui, "Add", 28.0).clicked() || enter) && !lab.input.trim().is_empty() {
            add = Some(lab.input.clone());
            if enter { field.request_focus(); }
        }
    });
    // Your other labels, narrowed by what is typed, to pick instead of typing the name again.
    let typed = lab.input.trim().to_lowercase();
    let offer: Vec<String> = lab.names().into_iter()
        .filter(|name| !on.contains(name) && name.to_lowercase().contains(&typed)).collect();
    if !offer.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.label(theme::muted("Your labels").size(12.5));
            for name in &offer {
                if kit::chip_toggle(ui, &short(name, 28), false).on_hover_text("Put this label on the question").clicked() { add = Some(name.clone()); }
            }
        });
    }
    if let Some(name) = add && lab.change(|labels| labels.assign(&entry.id, &name)).is_some() { lab.input.clear(); }
    label_note(ui, lab);
}
