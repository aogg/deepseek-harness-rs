(function () {
  'use strict';
  var dataEl = document.getElementById('dsh-auth-data');
  var data = { locales: { en: {}, zh: {} }, tokenInvalid: false };
  if (dataEl) {
    try { data = JSON.parse(dataEl.textContent || ''); } catch (_invalidData) {}
  }
  var locales = data.locales;
  var language = navigator.language.toLowerCase().startsWith('zh') ? 'zh' : 'en';
  var t = locales[language] || locales.en;
  document.documentElement.lang = language;
  document.title = t.authenticationTitle;
  var title = document.getElementById('title');
  if (title) title.textContent = t.authenticationTitle;
  var form = document.getElementById('token-form');
  var description = document.getElementById('description');
  if (description) {
    description.textContent = form === null && document.querySelector('dsh-device-pairing') === null
      ? t.authenticationUnavailable : t.authenticationDescription;
  }
  var clean = new URL(location.href);
  clean.searchParams.delete('token');
  history.replaceState(null, '', clean);
  if (form !== null) {
    var input = document.getElementById('token');
    var error = document.getElementById('token-error');
    var submit = document.getElementById('token-submit');
    var label = document.getElementById('token-label');
    var hint = document.getElementById('token-hint');
    if (label) label.textContent = t.tokenLabel;
    if (input) input.placeholder = t.tokenPlaceholder.replace('{url}', function () { return clean.origin + clean.pathname; });
    if (hint) hint.textContent = t.tokenHint;
    if (submit) submit.textContent = t.tokenSubmit;
    if (data.tokenInvalid && input && error) {
      error.textContent = t.tokenInvalid;
      input.setAttribute('aria-invalid', 'true');
    }
    if (input && error) {
      input.addEventListener('input', function () {
        input.removeAttribute('aria-invalid');
        error.textContent = '';
      });
    }
    var pending;
    form.addEventListener('submit', function (event) {
      event.preventDefault();
      if (pending !== undefined || !input || !error || !submit) return;
      var token = input.value.trim();
      if (!/^[A-Za-z0-9_-]{43}$/.test(token)) {
        try {
          var values = new URL(token).searchParams.getAll('token');
          token = values.length === 1 ? values.join('') : '';
        } catch (_invalidUrl) {
          token = '';
        }
      }
      if (!/^[A-Za-z0-9_-]{43}$/.test(token)) {
        error.textContent = t.tokenInvalid;
        input.setAttribute('aria-invalid', 'true');
        return;
      }
      var target = new URL(form.action);
      target.searchParams.set('token', token);
      var lifetime = new AbortController();
      var abort = lifetime.abort.bind(lifetime, undefined);
      window.addEventListener('pagehide', abort, { once: true });
      pending = lifetime;
      submit.disabled = true;
      submit.textContent = t.tokenPending;
      form.setAttribute('aria-busy', 'true');
      error.textContent = '';
      input.removeAttribute('aria-invalid');
      void fetch(target.href, {
        method: 'GET', credentials: 'same-origin', cache: 'no-store', redirect: 'follow', signal: lifetime.signal,
      }).then(function (response) {
        if (lifetime.signal.aborted) return;
        if (response.status === 200) {
          location.replace('./');
        } else {
          error.textContent = response.status === 401 ? t.tokenInvalid : t.tokenFailed;
          if (response.status === 401) input.setAttribute('aria-invalid', 'true');
        }
      }).catch(function () {
        if (!lifetime.signal.aborted) error.textContent = t.tokenFailed;
      }).finally(function () {
        window.removeEventListener('pagehide', abort);
        pending = undefined;
        submit.disabled = false;
        submit.textContent = t.tokenSubmit;
        form.removeAttribute('aria-busy');
      });
    });
  }

  // QR exchange keeps a full-page status and restores the sign-in choices on failure.
  var current = new URL(location.href);
  var qrToken = current.hash.slice(1);
  if (current.searchParams.get('login') !== 'qr' && qrToken.length === 0) return;
  var cleanQr = new URL(current.pathname, current);
  history.replaceState(null, '', cleanQr);
  var t2 = locales[document.documentElement.lang === 'zh' ? 'zh' : 'en'];
  var card = document.getElementById('auth-card');
  var pendingView = document.getElementById('qr-pending');
  var pendingStatus = document.getElementById('pending-status');
  var notice = document.getElementById('qr-notice');
  var status = document.getElementById('status');
  var open = document.getElementById('open');
  if (open) open.textContent = t2.open;
  function showError(message, checkApp) {
    delete document.body.dataset.qrPending;
    if (pendingView) pendingView.hidden = true;
    if (card) card.hidden = false;
    if (notice) notice.hidden = false;
    if (status) {
      status.textContent = message;
      status.setAttribute('role', 'alert');
    }
    if (notice) notice.dataset.state = 'error';
    if (open) open.hidden = !checkApp;
  }
  if (!/^[A-Za-z0-9_-]{43}$/.test(qrToken)) {
    showError(t2.invalid);
    return;
  }
  if (pendingStatus) pendingStatus.textContent = t2.pending;
  if (card) card.hidden = true;
  if (pendingView) pendingView.hidden = false;
  document.body.dataset.qrPending = '';
  var lifetime2 = new AbortController();
  var abort2 = function () {
    lifetime2.abort();
    showError(t2.networkFailed, true);
  };
  window.addEventListener('pagehide', abort2, { once: true });
  var target2 = new URL('__dsh-remote-connection/exchange', cleanQr);
  void fetch(target2.pathname + target2.search, {
    method: 'POST',
    credentials: 'same-origin',
    cache: 'no-store',
    redirect: 'error',
    headers: { 'content-type': 'text/plain' },
    body: qrToken,
    signal: lifetime2.signal,
  }).then(function (response) {
    if (lifetime2.signal.aborted) return;
    switch (response.status) {
      case 204: location.replace('./'); break;
      case 410: showError(t2.invalid); break;
      case 403: showError(t2.forbidden); break;
      case 503: showError(t2.unavailable); break;
      default: showError(t2.failed);
    }
  }).catch(function () {
    if (!lifetime2.signal.aborted) showError(t2.networkFailed, true);
  }).finally(function () {
    window.removeEventListener('pagehide', abort2);
  });
})();