(async (ids) => {
  // Reads each question's "View Question Code" page (read-only) from the signed-in MyOpenMath tab.
  const out = {};
  let login = false;
  for (const [qid, cid] of ids) {
    try {
      const response = await fetch(`/course/moddataset.php?id=${qid}&cid=${cid}`, { credentials: 'same-origin' });
      const doc = new DOMParser().parseFromString(await response.text(), 'text/html');
      if (doc.querySelector('input[name=username]') && !doc.querySelector('textarea[name=control]')) { login = true; break; }
      const field = (name) => { const e = doc.querySelector(`[name="${name}"]`); return e ? (e.value ?? '') : null; };
      if (field('control') === null) {
        out[qid] = { refused: (doc.body.innerText || '').replace(/\s+/g, ' ').slice(0, 160) };
      } else {
        out[qid] = {
          title: field('description') ?? '', qtype: field('qtype') ?? '', control: field('control') ?? '',
          qcontrol: field('qcontrol') ?? '', qtext: field('qtext') ?? '', answer: field('answer') ?? '',
          solution: field('solution') ?? '',
          images: [...doc.querySelectorAll('input[name^="imgvar-"]')].map((e) => e.value).filter(Boolean),
        };
      }
    } catch (e) {
      out[qid] = { refused: 'error: ' + e };
    }
    await new Promise((done) => setTimeout(done, 120));
  }
  return JSON.stringify({ login, out });
})
