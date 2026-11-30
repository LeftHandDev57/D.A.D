javascript:(() => {
  if (location.protocol !== 'https:' ||
      ['accounts.google.com', 'sso.cpm.org'].includes(location.hostname) ||
      Array.from(document.querySelectorAll('input[type=password]')).some(input => input.getClientRects().length)) {
    alert('Open a signed-in ebook chapter before sharing it with D.A.D.');
    return;
  }
  const section = document.querySelector('main, [role=main], article') || document.body;
  const text = window.getSelection()?.toString().trim() || section?.innerText?.trim();
  if (!text || text.length > 32000) {
    alert('Select a readable passage of up to 32,000 characters, then click this bookmark again.');
    return;
  }
  const packet = 'DADEBOOK1' + JSON.stringify({url: location.origin + location.pathname, text});
  Promise.resolve().then(() => navigator.clipboard.writeText(packet)).then(
    () => alert('Chapter copied. Paste it into D.A.D. under From an ebook.'),
    () => prompt('Copy the chapter packet, then paste it into D.A.D.', packet)
  );
})();
