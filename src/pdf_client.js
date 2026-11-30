(() => {
    const url = new URL("pdf_worker.mjs", document.baseURI);
    const pending = new Map();
    let worker, sequence = 0;

    function start() {
        const instance = new Worker(url, { type: "module" });
        instance.onmessage = ({ data: { id, pages, error } }) => {
            const job = pending.get(id);
            if (!job) return;
            pending.delete(id);
            if (error) job.reject(new Error(error));
            else job.resolve(pages);
        };
        const failed = () => {
            instance.terminate();
            worker = undefined;
            for (const job of pending.values()) job.reject(new Error("The PDF renderer could not start."));
            pending.clear();
        };
        instance.onerror = failed;
        instance.onmessageerror = failed;
        return instance;
    }

    window.dadRenderPdf = (bytes, requireAll) => new Promise((resolve, reject) => {
        worker ??= start();
        const id = ++sequence;
        pending.set(id, { resolve, reject });
        try {
            worker.postMessage({ id, bytes, requireAll }, [bytes.buffer]);
        } catch (error) {
            pending.delete(id);
            reject(error);
        }
    });
})();
