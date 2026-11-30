pub(crate) fn render(data: &[u8], require_all: bool) -> Result<Vec<Vec<u8>>, String> {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::hayro_syntax::Pdf;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
    const MAX_PDF_PAGES: usize = 30;
    const DPI: f32 = 150.0;

    let pdf = Pdf::new(data.to_vec()).map_err(|e| format!("{e:?}"))?;
    if require_all && pdf.pages().len() > MAX_PDF_PAGES {
        return Err(format!("Split this PDF into files of {MAX_PDF_PAGES} pages or fewer."));
    }
    let interpreter = InterpreterSettings::default();
    let cache = RenderCache::new();
    let settings = RenderSettings::default();
    let pixmap = PixmapSettings { x_scale: DPI / 72.0, y_scale: DPI / 72.0, bg_color: WHITE };
    let mut pages = Vec::new();
    for page in pdf.pages().iter().take(MAX_PDF_PAGES) {
        let rendered = render(page, &cache, &interpreter, &settings, &pixmap);
        pages.push(rendered.into_png().map_err(|e| format!("{e:?}"))?);
    }
    if pages.is_empty() {
        Err("the PDF has no pages".to_string())
    } else {
        Ok(pages)
    }
}
