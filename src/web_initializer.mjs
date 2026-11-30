export default function initialize() {
    const progress = document.getElementById("dad-startup-progress");
    const percent = document.getElementById("dad-startup-percent");
    const status = document.getElementById("vershion_loading_status");
    const detail = document.getElementById("dad-startup-detail");
    const splash = document.getElementById("vershion_loading");
    const mb = bytes => (bytes / 1_000_000).toFixed(1);

    function update(value, message, description) {
        if (value <= progress.value) return;
        progress.value = value;
        percent.textContent = value + "%";
        if (message) status.textContent = message;
        if (description) detail.textContent = description;
    }

    // The Rust runner fades this splash once it is ready, or removes it immediately
    // with reduced motion. It replaces the bar with an error message if startup fails.
    const ready = new MutationObserver(() => {
        if (splash.style.opacity === "0" || !splash.isConnected) {
            update(100, "D.A.D. is ready.", "Your workspace is ready to use.");
            ready.disconnect();
        } else if (!progress.isConnected) {
            ready.disconnect();
        }
    });
    ready.observe(splash, { attributes: true, attributeFilter: ["style"], childList: true, subtree: true });
    ready.observe(splash.parentNode, { childList: true });

    return {
        onProgress({ current, total }) {
            if (total <= 0) return;
            // Trunk counts decoded bytes against the build's uncompressed size.
            const value = Math.min(90, Math.floor(current / total * 90));
            if (value < 90) {
                update(value, undefined, `${mb(current)} of ${mb(total)} MB of app code received (uncompressed).`);
            } else {
                update(90, "Starting the app engine", "Your browser is preparing the code that runs D.A.D.");
            }
        },
        onSuccess() {
            update(95, "Assembling your workspace", "Getting fonts and browser storage ready.");
        },
        onFailure(error) {
            ready.disconnect();
            splash.getAnimations({ subtree: true }).forEach(animation => animation.cancel());
            progress.hidden = true;
            percent.hidden = true;
            detail.hidden = true;
            status.textContent = "D.A.D. couldn't load. Refresh to try again.";
            console.error("D.A.D. could not initialize WebAssembly", error);
        },
    };
}
