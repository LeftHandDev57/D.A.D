(() => {
  const query = location.search;
  history.replaceState(null, '', location.pathname);
  if (window.opener) window.opener.postMessage({type: 'dad-rauthy', query}, location.origin);
  // The opener receives postMessage asynchronously. Leave this window open so it can
  // distinguish a completed callback from a user closing the sign-in window early.
})();
