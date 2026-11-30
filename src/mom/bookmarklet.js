javascript:void (async () => {
    const say = message => alert('D.A.D. — ' + message);
    const editor = document.getElementById('control');
    if (!['https://www.myopenmath.com', 'https://myopenmath.com'].includes(location.origin)
        || location.pathname !== '/course/moddataset.php'
        || !editor || editor.disabled || !document.getElementById('qtext')) {
        say('Open Add New Question in MyOpenMath before clicking this bookmark.');
        return;
    }

    let copied = '';
    try {
        copied = await navigator.clipboard.readText();
    } catch {}
    if (!copied.startsWith('DADMOM1')) {
        copied = prompt('Paste the question from Copy This Question in D.A.D.') || '';
    }
    if (!copied.startsWith('DADMOM1')) return;

    let question;
    try {
        question = JSON.parse(copied.slice('DADMOM1'.length));
        for (const key of ['description', 'qtype', 'control', 'qtext', 'solution']) {
            if (typeof question?.[key] !== 'string') throw new Error('missing ' + key);
        }
    } catch {
        say('The copied question could not be read. Copy it again in D.A.D.');
        return;
    }

    const type = [...document.querySelectorAll('a[data-sn]')]
        .find(link => link.dataset.sn === question.qtype);
    if (type) type.click();
    if (document.getElementById('qtype')?.value !== question.qtype) {
        say('This editor could not select the question type. Use Copy fields individually in D.A.D.');
        return;
    }

    const fill = (id, value) => {
        const field = document.getElementById(id);
        if (!field || field.readOnly || field.disabled) throw new Error('field is unavailable');
        if (window.tinymce?.get(id)) {
            window.toggleeditor(id);
            if (window.tinymce.get(id)) throw new Error('source editor is unavailable');
        }
        const cm6 = (id === 'control' ? window.controlEditor : window.qEditor?.[id]);
        const cm5 = field.nextElementSibling?.CodeMirror;
        if (cm6?.dom === field.nextElementSibling && window.IMathASCM?.setValue) {
            window.IMathASCM.setValue(cm6, value);
            cm6.save();
        } else if (cm5) {
            cm5.setValue(value);
            cm5.save();
        } else {
            field.value = value;
            field.dispatchEvent(new Event('input', { bubbles: true }));
            field.dispatchEvent(new Event('change', { bubbles: true }));
        }
        if (field.value !== value.replace(/\r\n?/g, '\n')) throw new Error('field did not update');
    };

    try {
        fill('description', question.description);
        fill('control', question.control);
        fill('qtext', question.qtext);
        if (question.solution) {
            document.querySelector('a[onclick*="initsolneditor"]')?.click();
            fill('solution', question.solution);
            const usesRandom = document.querySelector('input[name="usesrand"]');
            if (!usesRandom?.checked) usesRandom?.click();
            if (!usesRandom?.checked) throw new Error('solution option is unavailable');
        }
    } catch {
        say('Some fields could not be filled. Check the editor and use Copy fields individually in D.A.D. before saving.');
        return;
    }
    say('Question filled. Review the fields, then press Save in MyOpenMath.');
})()
