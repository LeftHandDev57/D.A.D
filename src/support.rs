//! The Ko-fi support button on Settings > Help & community: "♡ Support", and a small panel with a
//! QR code and a "Support on Ko-fi" link (the same button as iniSHial's teacher pages and verSHion's).
//!
//! The QR image is compiled into the app (`assets/support/ko-fi.png`), so the web build loads
//! nothing from a third party; Ko-fi itself is a normal link out, opened the way every other
//! external link is (`platform::open_url`).
use egui::{Margin, Ui};

use crate::{kit, pageshell, theme};

/// Where "Support on Ko-fi" goes; the QR code encodes the same address.
pub const KOFI_URL: &str = "https://ko-fi.com/shuff57";
/// The panel's heading.
pub const HEADING: &str = "Support D.A.D";
/// The QR image's text alternative (and the label tests find it by).
pub const QR_ALT: &str = "QR code for ko-fi.com/shuff57";

/// 320 x 320, opaque black on white with its own quiet zone, so it scans on the dark theme too.
const QR_PNG: &[u8] = include_bytes!("../assets/support/ko-fi.png");
const OPEN_ID: &str = "support_panel_open";
const QR_ID: &str = "support_kofi_qr";
/// Drawn at half its pixel size: on a 2x screen every pixel lands on one, on 1x each QR module
/// stays a sharp block (nearest-neighbour), never a blur.
const QR_SIZE: f32 = 160.0;

/// What the person did in the panel this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    /// Closed it (Close, Esc, or a click outside it).
    Closed,
    /// Pressed "Support on Ko-fi"; the caller opens [`KOFI_URL`].
    OpenKofi,
}

pub fn is_open(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::new(OPEN_ID))).unwrap_or(false)
}

pub fn set_open(ctx: &egui::Context, open: bool) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(OPEN_ID), open));
}

/// The "♡ Support" button, in the quiet outline style of its neighbours. A press opens the panel.
pub fn button(ui: &mut Ui) -> egui::Response {
    let r = pageshell::outline(ui, &format!("{}  Support", egui_phosphor::regular::HEART));
    if r.clicked() {
        set_open(ui.ctx(), true);
    }
    r
}

/// The QR code, decoded once and kept in egui's memory.
fn qr_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let id = egui::Id::new(QR_ID);
    ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)).or_else(|| {
        let image = image::load_from_memory_with_format(QR_PNG, image::ImageFormat::Png).ok()?.into_rgba8();
        let rgba = egui::ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw());
        let texture = ctx.load_texture("Ko-fi QR code", rgba, egui::TextureOptions::NEAREST);
        ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
        Some(texture)
    })
}

/// The panel, while it is open: heading, a line of help, the QR code and "Support on Ko-fi".
/// Closing it is handled here; opening Ko-fi is left to the caller (see [`show`]).
pub fn panel(ctx: &egui::Context) -> Outcome {
    if !is_open(ctx) {
        return Outcome::Nothing;
    }
    let mut out = Outcome::Nothing;
    let modal = egui::Modal::new(egui::Id::new("support_panel"))
        .frame(kit::card().inner_margin(Margin::same(22)))
        .show(ctx, |ui| {
            ui.set_width(320.0_f32.min(ctx.content_rect().width() - 80.0).max(220.0));
            // The familiar corner ×, beside the heading (Esc and a click outside close it too).
            ui.horizontal(|ui| {
                ui.label(theme::serif(HEADING).size(22.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let x = ui.add(
                        egui::Button::new(egui::RichText::new(egui_phosphor::regular::X).font(theme::icon_font(16.0)).color(theme::muted_col()))
                            .fill(theme::hover_bg())
                            .corner_radius(16)
                            .min_size(egui::vec2(32.0, 32.0)),
                    );
                    x.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Close"));
                    if x.on_hover_text("Close").clicked() {
                        out = Outcome::Closed;
                    }
                });
            });
            ui.add_space(6.0);
            ui.add(egui::Label::new(theme::muted("Scan to support on your phone, or open Ko-fi here.")).wrap());
            ui.add_space(12.0);
            ui.vertical_centered(|ui| {
                if let Some(tex) = qr_texture(ctx) {
                    // The image is opaque white around the code, so a phone reads it on the dark card too.
                    ui.add(egui::Image::from_texture(&tex).fit_to_exact_size(egui::vec2(QR_SIZE, QR_SIZE)).corner_radius(6).alt_text(QR_ALT));
                }
                ui.add_space(14.0);
                if pageshell::primary(ui, "Support on Ko-fi").on_hover_text(KOFI_URL).clicked() {
                    out = Outcome::OpenKofi;
                }
            });
        });
    if out == Outcome::Nothing && modal.should_close() {
        out = Outcome::Closed;
    }
    if out == Outcome::Closed {
        set_open(ctx, false);
    }
    out
}

/// The panel, with "Support on Ko-fi" opening Ko-fi in the browser.
pub fn show(ctx: &egui::Context) {
    if panel(ctx) == Outcome::OpenKofi {
        crate::platform::open_url(KOFI_URL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{kittest::Queryable, Harness};

    /// The button and the panel, as Help & community draws them; `panel`, not `show`, so a test
    /// press of the link records the outcome instead of opening a browser.
    fn harness<'a>() -> Harness<'a, Outcome> {
        let mut first = true;
        Harness::builder().build_ui_state(
            move |ui, last: &mut Outcome| {
                if std::mem::take(&mut first) {
                    theme::setup(ui.ctx());
                    ui.ctx().request_repaint();
                    return;
                }
                button(ui);
                let o = panel(ui.ctx());
                if o != Outcome::Nothing {
                    *last = o;
                }
            },
            Outcome::Nothing,
        )
    }

    #[test]
    fn support_opens_a_panel_with_the_qr_code_and_the_kofi_link_and_close_closes_it() {
        let mut h = harness();
        h.run();
        assert!(h.query_by_label_contains(HEADING).is_none(), "the panel starts closed");
        h.get_by_label_contains("Support").click();
        h.run();
        assert!(h.query_by_label_contains(HEADING).is_some());
        assert!(h.query_by_label(QR_ALT).is_some(), "the QR image is drawn");
        h.get_by_label("Support on Ko-fi").click();
        h.run();
        assert_eq!(*h.state(), Outcome::OpenKofi);
        assert!(h.query_by_label_contains(HEADING).is_some(), "the link leaves the panel open");
        h.get_by_label("Close").click();
        h.run();
        assert_eq!(*h.state(), Outcome::Closed);
        assert!(h.query_by_label_contains(HEADING).is_none());
    }

    #[test]
    fn the_qr_image_decodes() {
        let img = image::load_from_memory_with_format(QR_PNG, image::ImageFormat::Png).unwrap();
        assert_eq!((img.width(), img.height()), (320, 320));
    }

    /// The old "Buy me a coffee" link is gone for good: no source, page or doc names that site.
    #[test]
    fn nothing_links_to_the_old_coffee_site() {
        // Built at run time, so this file does not match itself.
        let needle = ["buymea", "coffee"].concat();
        // Text only: docs/ also holds ~270 MB of screenshots.
        const TEXT: &[&str] = &["rs", "md", "html", "js", "css", "txt", "toml", "json"];
        fn walk(dir: &std::path::Path, needle: &str, hits: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for e in entries.flatten() {
                let p = e.path();
                let text = p.extension().and_then(|x| x.to_str()).is_some_and(|x| TEXT.contains(&x));
                if p.is_dir() {
                    walk(&p, needle, hits);
                } else if text && std::fs::read_to_string(&p).unwrap_or_default().to_lowercase().contains(needle) {
                    hits.push(p.display().to_string());
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut hits = Vec::new();
        for d in ["src", "docs", "server/web", "assets", "index.html"] {
            let p = root.join(d);
            if p.is_file() {
                if std::fs::read_to_string(&p).unwrap_or_default().to_lowercase().contains(&needle) {
                    hits.push(p.display().to_string());
                }
            } else {
                walk(&p, &needle, &mut hits);
            }
        }
        assert!(hits.is_empty(), "still mentions the old coffee link: {hits:?}");
    }
}
