import init, { render_pdf } from "./dad-pdf.js";

let runtime;
self.onmessage = async ({ data: { id, bytes, requireAll } }) => {
    try {
        runtime ??= init();
        await runtime;
        const pages = render_pdf(bytes, requireAll);
        self.postMessage({ id, pages }, pages.map(page => page.buffer));
    } catch (error) {
        runtime = undefined;
        self.postMessage({ id, error: String(error) });
    }
};
