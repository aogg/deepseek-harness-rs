(function () {
  'use strict';

  var pairingLocales = {
    en: {
      pairTitle: 'Pair this device',
      pairHint: 'After requesting, open Settings → Remote connection on another signed-in device. Match the pairing code and approve to sign in here automatically.',
      pairCreating: 'Requesting approval…',
      pairWaiting: 'Waiting for approval…',
      pairCancelling: 'Cancelling this request…',
      pairReplacing: 'Cancelling the previous request before requesting again…',
      pairChecking: 'Checking sign-in status…',
      pairRecovering: 'Reconnecting automatically…',
      pairRateLimited: 'Too many requests. Retrying shortly…',
      pairRateLimitError: 'Too many requests. Wait a moment, then request again.',
      pairCheckError: 'Could not confirm sign-in. Check your connection, then request again.',
      pairCode: 'Pairing code',
      pairRemaining: 'Expires in {time}',
      pairDenied: 'The request was denied. You can request again.',
      pairExpired: 'The request expired. Request again.',
      pairError: 'Could not complete pairing. Check your connection, then request again.',
      pairCreateError: 'Could not request pairing. Check your connection, then request again.',
      pairCancel: 'Cancel request',
      pairAgain: 'Request again'
    },
    zh: {
      pairTitle: '配对此设备',
      pairHint: '申请后，在另一台已登录设备的“设置 → 远程连接”核对配对码并批准，此设备将自动登录。',
      pairCreating: '正在申请配对…',
      pairWaiting: '正在等待批准…',
      pairCancelling: '正在取消申请…',
      pairReplacing: '正在取消原申请，随后重新申请…',
      pairChecking: '正在确认登录状态…',
      pairRecovering: '正在自动重新连接…',
      pairRateLimited: '请求过于频繁，稍后自动重试…',
      pairRateLimitError: '请求过于频繁，请稍后重新申请',
      pairCheckError: '无法确认登录状态，请检查网络后重新申请',
      pairCode: '配对码',
      pairRemaining: '剩余时间：{time}',
      pairDenied: '申请已被拒绝，可以重新申请',
      pairExpired: '申请已过期，请重新申请',
      pairError: '无法完成配对，请检查网络后重新申请',
      pairCreateError: '无法申请配对，请检查网络后重新申请',
      pairCancel: '取消申请',
      pairAgain: '重新申请'
    }
  };

  var pairingMethodLabels = {
    en: 'Request to pair', zh: '申请配对', de: 'Kopplung anfordern', es: 'Solicitar vinculación',
    fr: 'Demander l’association', ja: 'ペアリングを申請', pt: 'Solicitar pareamento', ru: 'Запросить сопряжение'
  };

  var pairingStyles = `
dsh-device-pairing{display:block;min-width:0}
.dsh-device-pairing-pairing{display:flex;flex-direction:column;gap:12px;min-width:0;font-size:13px;line-height:1.5}
.dsh-device-pairing-panel{display:flex;flex-direction:column;gap:12px}
.dsh-device-pairing-panel[hidden]{display:none}
.dsh-device-pairing-title{margin:0;font-size:14px;font-weight:500}
.dsh-device-pairing-hint,.dsh-device-pairing-message,.dsh-device-pairing-countdown{margin:0;color:var(--dsw-alias-label-secondary,color-mix(in srgb,currentColor 72%,transparent))}
.dsh-device-pairing-countdown{flex:none;font-variant-numeric:tabular-nums;white-space:nowrap}
.dsh-device-pairing-message{min-width:0;overflow-wrap:anywhere}
.dsh-device-pairing-message[role='alert'],.dsh-device-pairing-panel[data-state='denied'] .dsh-device-pairing-message,.dsh-device-pairing-panel[data-state='expired'] .dsh-device-pairing-message{grid-column:1/-1;padding:12px;border:0.5px solid color-mix(in srgb,var(--dsh-pairing-banner-color) 40%,transparent);border-radius:var(--dsw-radius-lg,12px);color:var(--dsw-alias-label-primary,light-dark(#222,#eee));line-height:20px}
.dsh-device-pairing-message[role='alert']{--dsh-pairing-banner-color:var(--dsw-alias-state-error-primary,light-dark(#ec1313,#f25a5a));background:color-mix(in srgb,var(--dsh-pairing-banner-color) 10%,transparent)}
.dsh-device-pairing-panel[data-state='denied'] .dsh-device-pairing-message,.dsh-device-pairing-panel[data-state='expired'] .dsh-device-pairing-message{--dsh-pairing-banner-color:var(--dsw-alias-state-warn-primary,light-dark(#bd720b,#e7a53c));background:var(--dsw-alias-state-warn-tertiary,color-mix(in srgb,var(--dsh-pairing-banner-color) 10%,transparent))}
.dsh-device-pairing-code{padding:8px 0;text-align:center;font-family:var(--ds-font-family-code,ui-monospace,SFMono-Regular,monospace);font-size:24px;font-weight:500;letter-spacing:3px;overflow-wrap:anywhere;color:var(--dsw-alias-label-primary,light-dark(#222,#eee))}
.dsh-device-pairing-feedback{display:grid;grid-template-columns:minmax(0,1fr) auto;align-items:center;gap:8px}
.dsh-device-pairing-countdown{grid-column:2}
.dsh-device-pairing-button{box-sizing:border-box;min-height:44px;padding:8px 12px;font:inherit;font-weight:500;border:0.5px solid var(--dsw-alias-border-l2,color-mix(in srgb,currentColor 16%,transparent));border-radius:var(--dsw-radius-sm,8px);color:var(--dsw-alias-label-primary,light-dark(#222,#eee));background:var(--dsw-alias-bg-layer-1,light-dark(#fff,#232324));cursor:pointer}
.dsh-device-pairing-button:disabled{cursor:default}
.dsh-device-pairing-button:disabled:not(.dsh-device-pairing-primary){color:var(--dsw-alias-label-tertiary,color-mix(in srgb,currentColor 48%,transparent))}
.dsh-device-pairing-button:focus-visible{outline-style:solid;outline-offset:2px}
.dsh-device-pairing-primary{font-size:14px;line-height:1.5;color:var(--dsw-alias-label-primary-foreground,light-dark(#fff,#222));background:var(--dsw-alias-button-primary-fill,light-dark(#222,#eee));border:0}
@media (hover:hover){
.dsh-device-pairing-button:hover:not(:disabled){background:var(--dsw-alias-interactive-bg-hover,light-dark(#f5f5f5,#303031))}
.dsh-device-pairing-primary:hover:not(:disabled){background:var(--dsw-alias-button-primary-hover,light-dark(#3c3c3d,#d4d4d4))}
}
`;

  var recovery = {
    requestTtlMs: 300000,
    pollIntervalMs: 2000,
    requestTimeoutMs: 10000,
    maxRetries: 3,
    retryMaxDelayMs: 10000
  };

  var styleNames = ['pairing', 'panel', 'title', 'hint', 'message', 'countdown', 'code', 'feedback', 'button', 'primary'];
  var styleClasses = {};
  for (var i = 0; i < styleNames.length; i++) styleClasses[styleNames[i]] = 'dsh-device-pairing-' + styleNames[i];

  function mountPairing(method, styles, t, requestLabel, browser, limits) {
    var doc = method.ownerDocument;
    var view = doc.defaultView;
    if (view === null) return function () {};
    var base = new URL('.', doc.baseURI);
    var credential;
    var ticket;
    var controller = new AbortController();
    var timer;
    var countdown;
    var deadline = 0;
    var busy = false;
    var active = true;
    var generation = 0;
    var operation = 'request';

    function ticketOf(value, held) {
      if (typeof value !== 'object' || value === null) return undefined;
      var id = value.id;
      var secret = value.secret;
      var code = value.code;
      var authority = value.authority;
      var sourceIp = value.sourceIp;
      var expiresInMs = value.expiresInMs;
      var pollIntervalMs = value.pollIntervalMs;
      if (id !== held.id || secret !== held.secret
        || typeof code !== 'string' || !/^[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{8}$/.test(code)
        || typeof authority !== 'string' || authority.length === 0
        || (sourceIp !== null && typeof sourceIp !== 'string')
        || typeof expiresInMs !== 'number' || !Number.isSafeInteger(expiresInMs) || expiresInMs <= 0
        || typeof pollIntervalMs !== 'number' || !Number.isSafeInteger(pollIntervalMs) || pollIntervalMs <= 0) return undefined;
      return { id: held.id, secret: held.secret, code: code, authority: authority, sourceIp: sourceIp, expiresInMs: expiresInMs, pollIntervalMs: pollIntervalMs };
    }

    function newCredential() {
      var bytes = view.crypto.getRandomValues(new Uint8Array(16));
      var uuid = new DataView(bytes.buffer);
      uuid.setUint8(6, (uuid.getUint8(6) & 15) | 64);
      uuid.setUint8(8, (uuid.getUint8(8) & 63) | 128);
      var hex = '';
      for (var n = 0; n < bytes.length; n++) hex += bytes[n].toString(16).padStart(2, '0');
      var id = hex.slice(0, 8) + '-' + hex.slice(8, 12) + '-' + hex.slice(12, 16) + '-' + hex.slice(16, 20) + '-' + hex.slice(20);
      var secretBytes = view.crypto.getRandomValues(new Uint8Array(32));
      var binary = '';
      for (var j = 0; j < secretBytes.length; j++) binary += String.fromCharCode(secretBytes[j]);
      var secret = view.btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
      return { id: id, secret: secret };
    }

    function makeButton(id, text) {
      var element = doc.createElement('button');
      element.id = id;
      element.type = 'button';
      element.className = styles.button || '';
      element.textContent = text;
      return element;
    }

    function current(version) { return active && version === generation; }

    var section = doc.createElement('section');
    section.className = styles.pairing || '';
    section.setAttribute('aria-labelledby', 'auth-pair-title');
    var title = doc.createElement('h2');
    title.id = 'auth-pair-title';
    title.className = styles.title || '';
    title.textContent = t.pairTitle;
    var start = makeButton('auth-pair-request', requestLabel);
    start.className = ((styles.button || '') + ' ' + (styles.primary || '')).trim();
    var panel = doc.createElement('div');
    panel.id = 'auth-pair-panel';
    panel.className = styles.panel || '';
    panel.hidden = true;
    var hint = doc.createElement('p');
    hint.className = styles.hint || '';
    hint.textContent = t.pairHint;
    var message = doc.createElement('p');
    message.className = styles.message || '';
    message.setAttribute('role', 'status');
    var code = doc.createElement('code');
    code.id = 'auth-pair-code';
    code.className = styles.code || '';
    code.setAttribute('aria-label', t.pairCode);
    code.hidden = true;
    var remaining = doc.createElement('p');
    remaining.id = 'auth-pair-countdown';
    remaining.className = styles.countdown || '';
    remaining.setAttribute('role', 'timer');
    remaining.setAttribute('aria-live', 'off');
    remaining.hidden = true;
    var feedback = doc.createElement('div');
    feedback.className = styles.feedback || '';
    var cancel = makeButton('auth-pair-cancel', t.pairCancel);
    cancel.hidden = true;
    feedback.append(message, remaining);
    panel.append(feedback);
    section.append(title, hint, code, start, cancel, panel);
    method.replaceChildren(section);

    var messages = {
      creating: t.pairCreating, waiting: t.pairWaiting, cancelling: t.pairCancelling, replacing: t.pairReplacing,
      checking: t.pairChecking, denied: t.pairDenied, expired: t.pairExpired, cancelled: '', error: t.pairError
    };

    function show(state, text) {
      var elapsed = credential !== undefined && view.performance.now() >= deadline;
      panel.hidden = state === 'cancelled';
      panel.dataset.state = state;
      message.textContent = text === undefined ? messages[state] : text;
      message.setAttribute('role', state === 'error' ? 'alert' : 'status');
      code.hidden = ticket === undefined;
      code.textContent = ticket === undefined ? '' : ticket.code.slice(0, 4) + ' ' + ticket.code.slice(4);
      remaining.hidden = ticket === undefined || elapsed || state === 'error';
      cancel.hidden = credential === undefined || elapsed || state === 'error' || state === 'checking';
      cancel.disabled = busy && state !== 'creating';
      start.textContent = state === 'creating' ? t.pairCreating : state === 'cancelled' ? requestLabel : t.pairAgain;
      start.disabled = busy;
    }

    function stop() {
      generation++;
      view.clearTimeout(timer);
      view.clearTimeout(countdown);
      controller.abort();
      controller = new AbortController();
      busy = false;
    }

    function terminal(state) {
      stop();
      credential = undefined;
      ticket = undefined;
      show(state);
    }

    function exchange(op, held, signal) {
      var attempt = new AbortController();
      return new Promise(function (resolve) {
        var settled = false;
        var timeout;
        function finish(reply) {
          if (settled) return;
          settled = true;
          view.clearTimeout(timeout);
          signal.removeEventListener('abort', abort);
          resolve(reply);
        }
        function abort() {
          attempt.abort();
          finish(undefined);
        }
        timeout = view.setTimeout(abort, limits.requestTimeoutMs);
        signal.addEventListener('abort', abort, { once: true });
        Promise.resolve().then(function () {
          var url = op === 'check' ? base : new URL('pairing/' + op, base);
          var options = {
            method: op === 'check' ? 'HEAD' : 'POST',
            credentials: 'same-origin',
            cache: 'no-store',
            redirect: 'error',
            signal: attempt.signal
          };
          if (op !== 'check') {
            options.headers = { 'content-type': 'application/json' };
            options.body = JSON.stringify(held);
          }
          return browser.request(url, options);
        }).then(function (response) {
          if (op === 'check' || response.status !== 200) {
            finish({ status: response.status, value: undefined });
            attempt.abort();
            return;
          }
          return response.json().then(function (value) { finish({ status: response.status, value: value }); });
        }).catch(function () { finish(undefined); });
      });
    }

    function pause(delay, signal) {
      return new Promise(function (resolve) {
        var wait;
        function finish() {
          view.clearTimeout(wait);
          signal.removeEventListener('abort', finish);
          resolve();
        }
        wait = view.setTimeout(finish, delay);
        signal.addEventListener('abort', finish, { once: true });
      });
    }

    function read(op, held, state, signal, failures) {
      if (failures === undefined) failures = 0;
      return exchange(op, held, signal).then(function (reply) {
        if (signal.aborted) return undefined;
        if (reply !== undefined && reply.status !== 429 && reply.status < 500) return reply;
        if (failures === limits.maxRetries) return reply;
        show(state, reply && reply.status === 429 ? t.pairRateLimited : t.pairRecovering);
        return pause(Math.min(limits.retryMaxDelayMs, limits.pollIntervalMs * Math.pow(2, failures)), signal)
          .then(function () { return signal.aborted ? undefined : read(op, held, state, signal, failures + 1); });
      });
    }

    function fail(text, reply) {
      stop();
      show('error', reply && reply.status === 429 ? t.pairRateLimitError : text);
    }

    function navigate() {
      stop();
      credential = undefined;
      ticket = undefined;
      browser.navigate(base.href);
    }

    function tick(held) {
      var milliseconds = deadline - view.performance.now();
      if (milliseconds <= 0) {
        void execute(operation === 'replace' || operation === 'cancel' ? operation : 'check', held);
        return;
      }
      var seconds = Math.ceil(milliseconds / 1000);
      remaining.textContent = t.pairRemaining.replace('{time}', Math.floor(seconds / 60) + ':' + String(seconds % 60).padStart(2, '0'));
      countdown = view.setTimeout(function () { tick(held); }, Math.min(1000, milliseconds));
    }

    function execute(next, held) {
      stop();
      operation = next;
      var version = generation;
      var signal = controller.signal;
      var expiring = next === 'check' || view.performance.now() >= deadline;
      busy = expiring || next !== 'status';
      var state = expiring ? 'checking' : next === 'request' ? 'creating' : next === 'replace' ? 'replacing' : next === 'cancel' ? 'cancelling' : 'waiting';
      show(state);
      var admission = expiring ? read('check', held, state, signal).then(function (reply) {
        if (!current(version)) return;
        if (reply && reply.status === 200) { navigate(); return; }
        if (!reply || reply.status !== 401) fail(t.pairCheckError, reply);
      }) : Promise.resolve();
      return admission.then(function () {
        if (!current(version)) return;
        if (!expiring) tick(held);
        var creation = ticket === undefined ? read('request', held, state, signal).then(function (reply) {
          if (!current(version)) return undefined;
          var received = reply && reply.status === 200 ? ticketOf(reply.value, held) : undefined;
          if (received === undefined) { fail(t.pairCreateError, reply); return undefined; }
          ticket = received;
          deadline = Math.min(deadline, view.performance.now() + received.expiresInMs);
          view.clearTimeout(countdown);
          if (!expiring) {
            if (view.performance.now() >= deadline) { void execute(next === 'request' ? 'check' : next, held); return undefined; }
            tick(held);
          }
          return received;
        }) : Promise.resolve(ticket);
        return creation.then(function (received) {
          if (!current(version) || received === undefined) return;
          if (next === 'request' && !expiring) {
            busy = false;
            show('waiting');
            timer = view.setTimeout(function () { void execute('status', held); }, received.pollIntervalMs);
            return;
          }
          return read(next === 'status' && !expiring ? 'status' : 'cancel', held, state, signal).then(function (reply) {
            if (!current(version)) return;
            var replyStatus = reply && reply.value && typeof reply.value === 'object' ? reply.value.status : undefined;
            if (reply && reply.status === 200 && replyStatus === 'completed') { navigate(); return; }
            if (reply && reply.status === 200 && replyStatus === 'expired' && !expiring) {
              deadline = view.performance.now();
              void execute(next === 'replace' || next === 'cancel' ? next : 'check', held);
              return;
            }
            if (reply && reply.status === 200 && (replyStatus === 'denied' || replyStatus === 'cancelled' || replyStatus === 'expired')) {
              terminal(expiring ? (next === 'cancel' ? 'cancelled' : 'expired') : replyStatus);
              if (next === 'replace') startRequest();
              return;
            }
            if (next === 'status' && reply && reply.status === 200 && replyStatus === 'pending') {
              show('waiting');
              timer = view.setTimeout(function () { void execute('status', held); }, received.pollIntervalMs);
            } else {
              fail(t.pairError, reply);
            }
          });
        });
      });
    }

    function startRequest() {
      if (!active || busy) return;
      if (credential === undefined) {
        credential = newCredential();
        deadline = view.performance.now() + limits.requestTtlMs;
        void execute('request', credential);
      } else {
        void execute('replace', credential);
      }
    }

    function cancelRequest() {
      if (active && credential !== undefined && (!busy || operation === 'request')) void execute('cancel', credential);
    }

    function suspend() { active = false; stop(); }

    function resume() {
      if (active) return;
      active = true;
      if (credential !== undefined) void execute(ticket === undefined ? 'request' : 'status', credential);
    }

    start.addEventListener('click', startRequest);
    cancel.addEventListener('click', cancelRequest);
    view.addEventListener('pagehide', suspend);
    view.addEventListener('pageshow', resume);
    return function () {
      suspend();
      credential = undefined;
      ticket = undefined;
      start.removeEventListener('click', startRequest);
      cancel.removeEventListener('click', cancelRequest);
      view.removeEventListener('pagehide', suspend);
      view.removeEventListener('pageshow', resume);
    };
  }

  if (typeof window === 'undefined' || typeof HTMLElement === 'undefined' || !window.customElements || customElements.get('dsh-device-pairing')) return;

  class DevicePairingElement extends HTMLElement {
    connectedCallback() {
      if (this.dispose !== undefined) return;
      var view = this.ownerDocument.defaultView;
      if (view === null) return;
      var language = view.navigator.language.toLowerCase();
      var t = language.indexOf('zh') === 0 ? pairingLocales.zh : pairingLocales.en;
      var label = pairingMethodLabels[language.replace(/-.*/, '')] || pairingMethodLabels.en;
      this.dispose = mountPairing(this, styleClasses, t, label, {
        request: view.fetch.bind(view),
        navigate: function (url) { view.location.href = url; }
      }, recovery);
      var style = this.ownerDocument.createElement('style');
      style.textContent = pairingStyles;
      this.prepend(style);
    }

    disconnectedCallback() {
      if (this.dispose !== undefined) this.dispose();
      this.dispose = undefined;
      this.replaceChildren();
    }
  }

  customElements.define('dsh-device-pairing', DevicePairingElement);
})();