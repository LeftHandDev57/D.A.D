(() => {
  const pending = new Map();
  window.dadRauthyStart = (url, state) => {
    const popup = window.open(url, '_blank', 'popup,width=680,height=780');
    if (!popup) return false;
    pending.set(state, new Promise(resolve => {
      const finish = value => {
        clearInterval(watch);
        clearTimeout(timeout);
        window.removeEventListener('message', receive);
        resolve(value);
      };
      const receive = event => {
        if (event.origin === location.origin && event.source === popup && event.data?.type === 'dad-rauthy') {
          finish(event.data.query);
          popup.close();
        }
      };
      const watch = setInterval(() => { if (popup.closed) finish(null); }, 500);
      const timeout = setTimeout(() => finish(null), 180000);
      window.addEventListener('message', receive);
    }));
    return true;
  };
  window.dadRauthyWait = state => {
    const callback = pending.get(state);
    pending.delete(state);
    return callback || Promise.resolve(null);
  };
})();
