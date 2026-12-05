render(model, { preserveDraft: false });

function submitInlineAnswers() {
  const envelope = {
    jz_input_form: 'v1',
    session_id: model.session_id,
    values: collect(),
    skipped: collectSkipped()
  };
  const jsonText = JSON.stringify(envelope, null, 2);
  resultEl.replaceChildren();
  const output = document.createElement('textarea');
  output.readOnly = true;
  output.rows = 10;
  output.value = jsonText;
  output.setAttribute('aria-label', t('json_label'));
  const copy = document.createElement('button');
  copy.type = 'button';
  copy.textContent = t('copy');
  copy.addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText(jsonText);
      copy.textContent = t('copied');
    } catch (_) {
      output.select();
    }
  });
  const note = document.createElement('p');
  note.textContent = t('paste_note');
  resultEl.append(output, copy, note);
  try {
    if (typeof sendPrompt === 'function') {
      sendPrompt((model.return_note || 'Form answers:') + '\n' + jsonText);
    }
  } catch (_) {}
}

onSkipAll = submitInlineAnswers;
sendButton.addEventListener('click', () => {
  if (advanceStep()) return;
  if (!validateAll([])) return;
  submitInlineAnswers();
});
