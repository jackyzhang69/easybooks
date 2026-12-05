const pageConfig = JSON.parse(document.getElementById('jzf-page').textContent);
const basePath = pageConfig.base;
const storageKey = 'jz-input-form-' + (model.session_id || '');
document.documentElement.lang = 'en';
document.title = t('title') + (model.product ? ' — ' + model.product : '');

window.__jzfFormatExpires = function (iso) {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '';
  let formatted = '';
  try {
    formatted = date.toLocaleString('en', { dateStyle: 'medium', timeStyle: 'short' });
  } catch (_) {
    formatted = date.toLocaleString('en');
  }
  return t('expires', { time: formatted });
};

function restoreStorage() {
  try {
    const raw = sessionStorage.getItem(storageKey);
    if (!raw) return;
    const parsed = JSON.parse(raw);
    if (parsed && parsed.values && typeof parsed.values === 'object') {
      const entries = Object.entries(parsed.values);
      for (const [path, value] of entries) draftValues.set(path, valueToRaw(value));
      if (entries.length) hasUnsentChanges = true;
    }
    if (parsed && Array.isArray(parsed.skipped)) {
      for (const path of parsed.skipped) {
        if (typeof path === 'string') {
          skippedSet.add(path);
          hasUnsentChanges = true;
        }
      }
    }
    if (parsed && typeof parsed.step === 'number') pendingStep = parsed.step;
  } catch (_) {}
}

let saveTimer = null;
function scheduleSave() {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    try {
      sessionStorage.setItem(storageKey, JSON.stringify({
        values: collect(),
        skipped: collectSkipped(),
        step: stepIndex
      }));
    } catch (_) {}
  }, 300);
}

let checkTimer = null;
function shouldRefreshChoice(changedPath) {
  for (const field of (model.fields || [])) {
    const state = fieldState.get(field.path);
    if (!state || !state.visible || !field.resolve) continue;
    if (field.control && field.control.kind === 'select') continue;
    if (Array.isArray(field.depends_on) && field.depends_on.includes(changedPath)) return true;
  }
  return false;
}

async function runChoiceCheck() {
  if (busy) return;
  const sentRevision = revision;
  try {
    const response = await fetch(basePath + '/check', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ values: collect(), skipped: collectSkipped() })
    });
    if (sentRevision !== revision || busy) return;
    let reply;
    try {
      reply = await response.json();
    } catch (_) {
      return;
    }
    if (sentRevision !== revision || busy) return;
    if (reply && reply.model && Array.isArray(reply.model.fields)) {
      render(reply.model, { preserveDraft: true, preserveFocus: true });
    }
  } catch (_) {}
}

onFieldChangedHook = changedPath => {
  scheduleSave();
  if (shouldRefreshChoice(changedPath)) {
    clearTimeout(checkTimer);
    checkTimer = setTimeout(runChoiceCheck, 800);
  }
};

onStepChangedHook = () => scheduleSave();

window.addEventListener('beforeunload', event => {
  if (!hasUnsentChanges) return;
  event.preventDefault();
  event.returnValue = '';
});

restoreStorage();
render(model, { preserveDraft: false });

function showSentScreen(summary) {
  if (saveTimer) {
    clearTimeout(saveTimer);
    saveTimer = null;
  }
  try {
    sessionStorage.removeItem(storageKey);
  } catch (_) {}
  hasUnsentChanges = false;
  const wrap = document.createElement('div');
  wrap.className = 'jzf-sent';
  const heading = document.createElement('h1');
  heading.textContent = t('sent_title');
  const body = document.createElement('p');
  body.textContent = t('sent_body');
  wrap.append(heading, body);
  if (summary && typeof summary === 'object') {
    const counts = document.createElement('p');
    counts.className = 'jzf-expires';
    counts.textContent = t('sent_counts', {
      answered: summary.answered ?? 0,
      skipped: summary.skipped ?? 0,
      manual: summary.manual ?? 0,
      target: model.skip_target || ''
    });
    wrap.append(counts);
  }
  root.replaceChildren(wrap);
}

async function sendToServer() {
  if (busy) return;
  if (advanceStep()) return;
  if (!validateAll([])) return;
  if (checkTimer) {
    clearTimeout(checkTimer);
    checkTimer = null;
  }
  busy = true;
  sendButton.disabled = true;
  sendButton.textContent = t('sending');
  resultEl.textContent = '';
  try {
    const response = await fetch(basePath + '/send', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ values: collect(), skipped: collectSkipped() })
    });
    let reply = null;
    try {
      reply = await response.json();
    } catch (_) {
      resultEl.textContent = t('failure', {
        product: model.product || 'the form service',
        code: 'HTTP ' + response.status
      });
      return;
    }
    if (reply && reply.sent === true) {
      showSentScreen(reply.summary);
      return;
    }
    if (response.status === 409) {
      if (reply && reply.model && Array.isArray(reply.model.fields)) {
        render(reply.model, { preserveDraft: true });
        validateAll(reply.issues || []);
        return;
      }
      resultEl.textContent = t('expired');
      return;
    }
    if (response.status === 410) {
      resultEl.textContent = t('expired');
      return;
    }
    const code = (reply && reply.error) ? reply.error : ('HTTP ' + response.status);
    resultEl.textContent = t('failure', {
      product: model.product || 'the form service',
      code
    });
  } catch (_) {
    resultEl.textContent = t('failure', {
      product: model.product || 'the form service',
      code: 'network error'
    });
  } finally {
    busy = false;
    if (sendButton.isConnected) {
      sendButton.disabled = false;
      sendButton.textContent = sendLabel();
    }
  }
}

onSkipAll = sendToServer;
sendButton.addEventListener('click', sendToServer);
