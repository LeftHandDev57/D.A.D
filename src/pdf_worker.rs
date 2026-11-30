#[cfg(target_arch = "wasm32")]
mod pdf_render;

fn main() {}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn render_pdf(data: &[u8], require_all: bool) -> Result<js_sys::Array, wasm_bindgen::JsValue> {
    let pages = pdf_render::render(data, require_all).map_err(|error| wasm_bindgen::JsValue::from_str(&error))?;
    Ok(pages.iter().map(|page| js_sys::Uint8Array::from(page.as_slice())).collect())
}
